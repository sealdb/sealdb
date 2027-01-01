// core path: HashAgg for COUNT/SUM/AVG/MIN/MAX + GROUP BY + HAVING, including
// inline `WITH ROLLUP` grouping sets and single/multi-round spill partitioning.
// `StreamAggExec` enables the ordered streaming path (`streaming`): input rows
// are consumed incrementally and each group is emitted once its key changes, so
// scalar aggregation and sorted GROUP BY never materialize the full input.
// Completeness wave / not this feature: parallel partial-aggregation workers
// (AggFunc partial states are not serialized), GROUP BY expression pushdown,
// AVG decimal scale.
use crate::aggfuncs::{build_agg_func, is_agg_name};
use crate::aggregate::agg_spill::{add_to_partition, new_partitions};
use crate::internal::exec::Executor;
use crate::join::apply::SubqueryEvalCtx;
use sealdb_errno::Result;
use sealdb_expression::{eval_expr_with_row, eval_filter, truthy};
use sealdb_parser::ast::SelectStmt;
use sealdb_parser::ast::expressions::{
    ColumnNameExpr, ExprNode, FuncCallExpr, InSubqueryExpr, RowExpr,
};
use sealdb_parser::format::RestoreCtx;
use sealdb_types::Datum;
use sealdb_util::chunk::{Chunk, DataInDiskByRows, mem_row_limit};
use sealdb_util::collate::{CollateMode, key_bytes};
use std::collections::HashMap;

// `Const` carries a `Datum`; boxing it would slow the hot per-row path.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum OutputItem {
    Group(usize),
    Agg(usize),
    /// Literal / constant select item (always legal under ONLY_FULL_GROUP_BY).
    Const(Datum),
    /// `*` / `t.*`: expanded against the child's schema once the child is
    /// open. The payload is the table qualifier of `t.*` (`None` for `*`).
    Star(Option<String>),
    /// Non-grouped column allowed when sql_mode lacks ONLY_FULL_GROUP_BY
    /// (MySQL "any value" — first row in the group).
    Any(usize),
    /// Expression over aggregates (`count(*) > 0`): evaluated once the group's
    /// aggregate results are known, with aggregate calls rewritten to columns.
    Expr(ExprNode),
}

pub struct HashAggExec {
    child: Box<dyn Executor>,
    group_by: Vec<ExprNode>,
    any_exprs: Vec<ExprNode>,
    agg_specs: Vec<FuncCallExpr>,
    outputs: Vec<OutputItem>,
    extra_aggs: usize,
    having: Option<ExprNode>,
    /// Correlated SELECT-list / HAVING subqueries (`Apply` is flattened here).
    subquery: Option<SubqueryEvalCtx>,
    filter_schema: Vec<String>,
    /// Entries of `filter_schema` that trail the select-list output names:
    /// nested and HAVING-only aggregate results. Tracked separately because
    /// [`Self::with_order_columns`] appends output names to `schema` after
    /// construction, so `schema.len()` no longer marks that boundary.
    filter_tail_len: usize,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    mem_limit: usize,
    spilled: bool,
    emitted: bool,
    /// Collation of each `GROUP BY` key, so equal-under-collation values
    /// (`'a'`/`'A'` in `utf8mb4_general_ci`) land in one group.
    group_collations: Vec<CollateMode>,
    /// Inputs of each aggregate, in evaluation order: the arguments followed by
    /// any `ORDER BY` keys.
    agg_inputs: Vec<Vec<ExprNode>>,
    /// Collation of each aggregate input (aligned with `agg_inputs`).
    agg_collations: Vec<Vec<CollateMode>>,
    /// `GROUP BY ... WITH ROLLUP`: number of group-by keys to roll up
    /// (`0` = plain grouping). Each input row contributes to all
    /// `rollup_levels + 1` grouping sets — `(k0..kn)`, `(k0..kn-1)`, …,
    /// `()` — with the trailing keys nullified, like TiDB's `Expand`.
    rollup_levels: usize,
    /// Ordered streaming aggregation (`StreamAggExec`): rows are pulled one at
    /// a time in `next()`, and a group is flushed as soon as the input group
    /// key changes. Disabled for `WITH ROLLUP`, which fans one row out to
    /// several grouping sets.
    streaming: bool,
    stream_input_schema: Vec<String>,
    stream_current: Option<(Vec<u8>, GroupState)>,
    stream_chunk: Option<Chunk>,
    stream_pos: usize,
    stream_had_input: bool,
    stream_input_rows: usize,
    stream_done: bool,
}

impl HashAggExec {
    pub fn new(select: &SelectStmt, child: Box<dyn Executor>) -> Result<Self> {
        Self::new_with_from_columns(select, child, &[])
    }

    /// `from_columns` are the FROM clause's qualified column names. The child's
    /// own schema is empty until `open` for lazily built inputs, so GROUP BY /
    /// HAVING name resolution needs the logical FROM schema up front.
    pub fn new_with_from_columns(
        select: &SelectStmt,
        child: Box<dyn Executor>,
        from_columns: &[String],
    ) -> Result<Self> {
        let mut agg_specs = Vec::new();
        let mut nested_agg_names: Vec<String> = Vec::new();
        let mut any_exprs = Vec::new();
        let mut outputs = Vec::new();
        let mut schema = Vec::new();
        // MySQL/TiDB: `GROUP BY alias` resolves to the select-list expression.
        // Resolve before matching fields so an aliased grouping expression
        // (`LEFT(product, 4) AS prod … GROUP BY prod`) is read from the group
        // key, which is what `WITH ROLLUP` nullifies. A name that is also a
        // base column stays a column: `select c1 as c2 … group by c2` groups
        // by the base `c2`, not by `c1`.
        let child_schema = if from_columns.is_empty() {
            child.schema().to_vec()
        } else {
            from_columns.to_vec()
        };
        let group_by: Vec<ExprNode> = select
            .group_by
            .iter()
            .map(|g| rewrite_group_by_alias(g, select, &child_schema))
            .collect();
        // HAVING aggregate arguments are built over the child plan (so
        // `sum(c2)` reads the base column); a name that is missing there can
        // only be a SELECT alias (`having sum(a) = 1` with `c1 as a`).
        let having_ast = select
            .having
            .as_ref()
            .map(|h| resolve_having_agg_args(h, select, &child_schema));
        for field in &select.fields {
            // `*` is lowered to a literal `*` so the planner can recognise a
            // star select; the aggregate still has to project every column of
            // the child (TiDB expands it in `buildProjection`).
            if let Some(table) = star_table(&field.expr) {
                // The child's schema is only known after `open`, so remember a
                // marker and expand it there (TiDB expands `*` in buildProjection).
                schema.push(String::new());
                outputs.push(OutputItem::Star(table));
                continue;
            }
            // TiDB `buildProjectionFieldNameFromExpressions`: an explicit alias
            // wins, a bare column keeps its column name (`t1. col1` → `col1`),
            // otherwise field.Text() (orig_text) without backticks.
            let name = select_field_schema_name(field);
            schema.push(name);
            if let ExprNode::Func(func) = &field.expr
                && is_agg_name(&func.name)
            {
                outputs.push(OutputItem::Agg(agg_specs.len()));
                agg_specs.push(resolve_agg_order_by(func)?);
                continue;
            }
            if let ExprNode::Value(v) = &field.expr {
                outputs.push(OutputItem::Const(v.datum.clone()));
                continue;
            }
            // A window field is evaluated by `WindowExec` over this aggregate's
            // output; the aggregate child must not try to evaluate it per row.
            if matches!(&field.expr, ExprNode::Window(_)) {
                outputs.push(OutputItem::Const(Datum::Null));
                continue;
            }
            if let Some(idx) = group_by
                .iter()
                .position(|g| restore_expr(g).eq_ignore_ascii_case(&restore_expr(&field.expr)))
            {
                outputs.push(OutputItem::Group(idx));
                continue;
            }
            // `count(*) > 0`: an aggregate nested in a wider expression. Add the
            // aggregate to the group state and defer the outer expression to
            // the finish step (`rewrite_having` maps aggregate calls to the
            // output column names those results are exposed under).
            let nested = collect_aggs(&field.expr);
            if !nested.is_empty() {
                for agg in &nested {
                    let restored = restore_expr(&ExprNode::Func(agg.clone()));
                    if agg_specs.iter().any(|existing| {
                        restore_expr(&ExprNode::Func(existing.clone()))
                            .eq_ignore_ascii_case(&restored)
                    }) {
                        continue;
                    }
                    agg_specs.push(resolve_agg_order_by(agg)?);
                    nested_agg_names.push(restored);
                }
                outputs.push(OutputItem::Expr(rewrite_having(&field.expr, select)));
                continue;
            }
            // Loose sql_mode / session already rejected ONLY_FULL_GROUP_BY violations.
            outputs.push(OutputItem::Any(any_exprs.len()));
            any_exprs.push(field.expr.clone());
        }
        let mut extra_aggs = 0;
        let mut filter_schema = schema.clone();
        filter_schema.extend(nested_agg_names);
        if let Some(having) = &having_ast {
            for agg in collect_aggs(having) {
                let restored = restore_expr(&ExprNode::Func(agg.clone()));
                if filter_schema
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&restored))
                    || agg_specs.iter().any(|existing| {
                        restore_expr(&ExprNode::Func(existing.clone()))
                            .eq_ignore_ascii_case(&restored)
                    })
                {
                    continue;
                }
                extra_aggs += 1;
                outputs.push(OutputItem::Agg(agg_specs.len()));
                agg_specs.push(resolve_agg_order_by(&agg)?);
                filter_schema.push(restored);
            }
        }
        let having = having_ast.as_ref().map(|expr| rewrite_having(expr, select));
        // `GROUP_CONCAT` warning labels qualify the argument with the source
        // table (`db.t.a`); the parsed column only carries a table name when
        // the query spelled it explicitly, so fill it in for a single-table
        // FROM.
        if select.joins.is_empty()
            && select.from_item.is_none()
            && let Some(from) = &select.from
        {
            let table = from.resolve_name().to_string();
            for spec in &mut agg_specs {
                if spec.name.eq_ignore_ascii_case("GROUP_CONCAT")
                    && let Some(ExprNode::Column(col)) = spec.args.first_mut()
                    && col.table.is_none()
                {
                    col.table = Some(table.clone());
                }
            }
        }
        let agg_inputs: Vec<Vec<ExprNode>> = agg_specs
            .iter()
            .map(|spec| {
                let mut inputs = spec.args.clone();
                inputs.extend(spec.order_by.iter().map(|(expr, _)| expr.clone()));
                inputs
            })
            .collect();
        let agg_collations = vec![Vec::new(); agg_specs.len()];
        let rollup_levels = if select.with_rollup {
            group_by.len()
        } else {
            0
        };
        // ROLLUP rows fan out into several grouping sets, so routing input rows
        // by their base key could split one rolled-up group across spill
        // partitions. Keep the whole input in memory when rolling up.
        let mem_limit = if rollup_levels > 0 {
            usize::MAX
        } else {
            mem_row_limit()
        };
        Ok(Self {
            child,
            group_by,
            any_exprs,
            agg_specs,
            outputs,
            extra_aggs,
            having,
            subquery: None,
            filter_tail_len: filter_schema.len() - schema.len(),
            filter_schema,
            schema,
            rows: Vec::new(),
            mem_limit,
            spilled: false,
            emitted: false,
            group_collations: Vec::new(),
            agg_inputs,
            agg_collations,
            rollup_levels,
            streaming: false,
            stream_input_schema: Vec::new(),
            stream_current: None,
            stream_chunk: None,
            stream_pos: 0,
            stream_had_input: false,
            stream_input_rows: 0,
            stream_done: false,
        })
    }

    /// Enable ordered streaming aggregation (`StreamAggExec`): consume the
    /// child incrementally and emit a group once its key changes.
    pub(crate) fn into_streaming(mut self) -> Self {
        self.streaming = true;
        self
    }

    /// Collations for each aggregate's inputs, aligned with `agg_specs`: the
    /// argument collations followed by the `ORDER BY` key collations.
    pub(crate) fn with_agg_collations(mut self, modes: Vec<Vec<CollateMode>>) -> Self {
        if modes.len() == self.agg_specs.len() {
            self.agg_collations = modes;
        }
        self
    }

    /// The aggregate calls this executor evaluates, in output order.
    pub(crate) fn agg_specs(&self) -> &[FuncCallExpr] {
        &self.agg_specs
    }

    /// Expose additional first-row columns that `ORDER BY` needs but the
    /// SELECT list does not carry. TiDB keeps a `firstrow(col)` item in the
    /// aggregate's output schema for such keys and trims it in a Projection
    /// above; the executor mirrors that by appending the column here and
    /// letting the Sort/TopN builder trim the extra trailing columns.
    ///
    /// `columns` are base column names resolved against the child schema.
    pub(crate) fn with_order_columns(mut self, columns: &[String]) -> Self {
        for name in columns {
            if self.schema.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                continue;
            }
            let idx = self.any_exprs.len();
            // Child schemas may be bare (`d`) while the aggregate's FROM column
            // is qualified (`t.d`): bind a qualified reference by its table so
            // the row evaluator matches the bare column.
            let (table, column) = match name.rsplit_once('.') {
                Some((qualifier, column)) => (
                    qualifier.rsplit('.').next().map(str::to_string),
                    column.to_string(),
                ),
                None => (None, name.clone()),
            };
            self.any_exprs.push(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table,
                name: column,
            }));
            self.outputs.push(OutputItem::Any(idx));
            self.schema.push(name.clone());
        }
        self
    }

    /// `GROUP BY` key collations, in `select.group_by` order.
    pub(crate) fn with_group_collations(mut self, modes: Vec<CollateMode>) -> Self {
        self.group_collations = modes;
        self
    }

    pub(crate) fn with_subquery(mut self, subquery: SubqueryEvalCtx) -> Self {
        self.subquery = Some(subquery);
        self
    }

    /// Evaluate `expr` against one input row, materializing any subquery first.
    fn eval(&mut self, expr: &ExprNode, schema: &[String], row: &[Datum]) -> Result<Datum> {
        match self.subquery.as_mut() {
            Some(ctx) => ctx.eval(expr, schema, row),
            None => eval_expr_with_row(expr, schema, row),
        }
    }

    fn eval_bool(&mut self, expr: &ExprNode, schema: &[String], row: &[Datum]) -> Result<bool> {
        if self.subquery.is_none() {
            return eval_filter(expr, schema, row);
        }
        let value = self.eval(expr, schema, row)?;
        Ok(truthy(&value).unwrap_or(false))
    }

    pub fn with_mem_limit(mut self, mem_limit: usize) -> Self {
        self.mem_limit = mem_limit;
        self
    }

    /// `SELECT * … GROUP BY`: the child's output columns are only known after
    /// `open`, so expand the star marker into one output per child column then.
    fn expand_stars(&mut self) {
        if !self
            .outputs
            .iter()
            .any(|item| matches!(item, OutputItem::Star(_)))
        {
            return;
        }
        let split = self.filter_schema.len() - self.filter_tail_len;
        let mut tail = self.filter_schema.split_off(split);
        let mut schema = Vec::with_capacity(self.schema.len());
        let mut outputs = Vec::with_capacity(self.outputs.len());
        let mut names = std::mem::take(&mut self.schema).into_iter();
        for item in std::mem::take(&mut self.outputs) {
            if let OutputItem::Star(table) = &item {
                // The star field's placeholder name is replaced by the child's
                // column names.
                let _ = names.next();
                let star_cols = expand_star_fields(self.child.schema(), table.as_deref());
                for (expr, col_name) in &star_cols {
                    schema.push(col_name.clone());
                    let idx = self.any_exprs.len();
                    self.any_exprs.push(expr.clone());
                    outputs.push(OutputItem::Any(idx));
                }
            } else {
                // HAVING-only aggregates have an output slot but no schema
                // name; they trail the visible columns.
                if let Some(name) = names.next() {
                    schema.push(name);
                }
                outputs.push(item);
            }
        }
        let mut filter_schema = schema.clone();
        filter_schema.append(&mut tail);
        self.schema = schema;
        self.outputs = outputs;
        self.filter_schema = filter_schema;
    }

    pub fn spilled(&self) -> bool {
        self.spilled
    }
}

impl Executor for HashAggExec {
    fn open(&mut self) -> Result<()> {
        self.child.open()?;
        self.expand_stars();
        // Agg over a binary-charset column (e.g. `min(col_3) as r4`) inherits
        // binary so LOWER/UPPER on the alias stay no-ops.
        for (i, item) in self.outputs.iter().enumerate() {
            let OutputItem::Agg(ai) = item else {
                continue;
            };
            let Some(name) = self.schema.get(i) else {
                continue;
            };
            let func = &self.agg_specs[*ai];
            let inherits = !func.args.is_empty()
                && func.args.iter().all(|arg| match arg {
                    ExprNode::Column(col) => sealdb_expression::column_base_is_binary(&col.name),
                    // Constants / non-columns don't block inheritance when at
                    // least one Column arg is binary (checked below).
                    _ => true,
                })
                && func
                    .args
                    .iter()
                    .any(|arg| matches!(arg, ExprNode::Column(col) if sealdb_expression::column_base_is_binary(&col.name)));
            if inherits {
                sealdb_expression::note_binary_column(name);
            }
        }
        self.spilled = false;
        let input_schema = self.child.schema().to_vec();
        if self.streaming && self.rollup_levels == 0 {
            self.stream_input_schema = input_schema;
            self.stream_current = None;
            self.stream_chunk = None;
            self.stream_pos = 0;
            self.stream_had_input = false;
            self.stream_input_rows = 0;
            self.stream_done = false;
            self.emitted = false;
            self.rows.clear();
            return Ok(());
        }
        let mut buf: Vec<Vec<Datum>> = Vec::new();
        let mut parts: Option<Vec<DataInDiskByRows>> = None;
        let mut input_rows = 0usize;
        while let Some(chunk) = self.child.next()? {
            input_rows += chunk.num_rows();
            for i in 0..chunk.num_rows() {
                let row = chunk.get_row(i);
                if parts.is_none() && buf.len() >= self.mem_limit {
                    let mut files = new_partitions()?;
                    for existing in buf.drain(..) {
                        self.write_partition(&mut files, &input_schema, &existing)?;
                    }
                    parts = Some(files);
                    self.spilled = true;
                }
                if let Some(files) = parts.as_mut() {
                    self.write_partition(files, &input_schema, &row)?;
                } else {
                    buf.push(row);
                }
            }
        }
        if self.group_by.is_empty() {
            sealdb_planner::core::explain::record_scalar_agg_input_rows(input_rows);
        }
        if let Some(mut files) = parts {
            for file in &mut files {
                file.finish_write()?;
            }
            self.aggregate_finished_partitions(files, &input_schema, 0)?;
        } else {
            self.aggregate_rows(&input_schema, buf, true)?;
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.streaming && self.rollup_levels == 0 {
            return self.next_streaming();
        }
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        let mut chunk = Chunk::new(self.schema.len(), self.rows.len());
        for row in self.rows.drain(..) {
            chunk.append_row(row);
        }
        Ok(Some(chunk))
    }

    fn close(&mut self) -> Result<()> {
        self.child.close()
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

struct GroupState {
    keys: Vec<Datum>,
    /// First input row's grouping keys before `WITH ROLLUP` nullifies them.
    /// TiDB keeps a `firstrow(col)` for outer references (e.g. a scalar
    /// subquery correlated to a grouping column) on rolled-up rows.
    first_keys: Vec<Datum>,
    any_vals: Vec<Datum>,
    aggs: Vec<Box<dyn crate::aggfuncs::AggFunc>>,
}

/// Incremental grouping state: rows can be fed one at a time (chunk streaming
/// and partition files) instead of materializing the whole input first.
/// TiDB's HashAgg emits groups in first-seen (insertion) order, which matters
/// for unsorted `GROUP BY` goldens.
struct AggState {
    groups: Vec<GroupState>,
    group_index: HashMap<Vec<u8>, usize>,
}

impl AggState {
    fn new() -> Self {
        Self {
            groups: Vec::new(),
            group_index: HashMap::new(),
        }
    }
}

/// Maximum re-partition rounds for one spilled HashAgg partition. A single
/// group key cannot be split further, so recursion also stops early when a
/// re-partition makes no progress.
const MAX_AGG_SPILL_ROUNDS: usize = 4;

/// Output chunk size for the ordered streaming aggregation path.
const STREAM_AGG_CHUNK_ROWS: usize = 1024;

impl HashAggExec {
    fn next_streaming(&mut self) -> Result<Option<Chunk>> {
        loop {
            if self.rows.len() >= STREAM_AGG_CHUNK_ROWS
                || (self.stream_done && !self.rows.is_empty())
            {
                return Ok(Some(self.take_output_chunk()));
            }
            if self.rows.is_empty() && self.stream_done {
                return Ok(None);
            }
            let Some(row) = self.next_stream_row()? else {
                self.finish_stream()?;
                self.stream_done = true;
                continue;
            };
            let input_schema = self.stream_input_schema.clone();
            self.stream_feed_row(&input_schema, &row)?;
        }
    }

    fn take_output_chunk(&mut self) -> Chunk {
        let take = self.rows.len().min(STREAM_AGG_CHUNK_ROWS);
        let mut chunk = Chunk::new(self.schema.len(), take);
        for row in self.rows.drain(..take) {
            chunk.append_row(row);
        }
        chunk
    }

    fn next_stream_row(&mut self) -> Result<Option<Vec<Datum>>> {
        loop {
            if let Some(chunk) = &self.stream_chunk
                && self.stream_pos < chunk.num_rows()
            {
                let row = chunk.get_row(self.stream_pos);
                self.stream_pos += 1;
                return Ok(Some(row));
            }
            self.stream_chunk = None;
            self.stream_pos = 0;
            match self.child.next()? {
                Some(chunk) => {
                    self.stream_chunk = Some(chunk);
                    self.stream_pos = 0;
                }
                None => return Ok(None),
            }
        }
    }

    fn stream_feed_row(&mut self, input_schema: &[String], row: &[Datum]) -> Result<()> {
        let group_by = self.group_by.clone();
        let any_exprs = self.any_exprs.clone();
        let agg_inputs = self.agg_inputs.clone();
        let agg_collations = self.agg_collations.clone();
        let keys = group_by
            .iter()
            .map(|expr| self.eval(expr, input_schema, row))
            .collect::<Result<Vec<_>>>()?;
        let map_key = encode_group_key(&keys, &self.group_collations);
        let inputs: Vec<Vec<Datum>> = agg_inputs
            .iter()
            .map(|exprs| {
                exprs
                    .iter()
                    .map(|expr| self.eval(expr, input_schema, row))
                    .collect::<Result<Vec<_>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        self.stream_had_input = true;
        self.stream_input_rows += 1;
        let same_group = self
            .stream_current
            .as_ref()
            .is_some_and(|(current, _)| *current == map_key);
        if !same_group {
            if let Some((_, group)) = self.stream_current.take() {
                let GroupState {
                    keys,
                    first_keys,
                    any_vals,
                    mut aggs,
                } = group;
                self.push_group(&keys, &first_keys, &any_vals, &mut aggs, false)?;
            }
            let any_vals = any_exprs
                .iter()
                .map(|expr| {
                    // SELECT-list subqueries run once the group's aggregates
                    // are finalized (`finish_row`), like HashAgg's `feed_row`.
                    if expr.has_subquery() {
                        Ok(Datum::Null)
                    } else {
                        self.eval(expr, input_schema, row)
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            let aggs = self
                .agg_specs
                .iter()
                .zip(agg_collations.iter())
                .map(|(spec, collations)| build_agg_func(spec, collations))
                .collect::<Result<Vec<_>>>()?;
            self.stream_current = Some((
                map_key,
                GroupState {
                    keys: keys.clone(),
                    first_keys: keys,
                    any_vals,
                    aggs,
                },
            ));
        }
        let (_, group) = self
            .stream_current
            .as_mut()
            .expect("stream grouping state present");
        for (values, agg) in inputs.iter().zip(group.aggs.iter_mut()) {
            agg.update_row(values)?;
        }
        Ok(())
    }

    fn finish_stream(&mut self) -> Result<()> {
        if let Some((_, group)) = self.stream_current.take() {
            let GroupState {
                keys,
                first_keys,
                any_vals,
                mut aggs,
            } = group;
            self.push_group(&keys, &first_keys, &any_vals, &mut aggs, false)?;
        } else if self.group_by.is_empty() && !self.stream_had_input {
            let mut aggs = self
                .agg_specs
                .iter()
                .zip(self.agg_collations.iter())
                .map(|(spec, collations)| build_agg_func(spec, collations))
                .collect::<Result<Vec<_>>>()?;
            self.push_group(&[], &[], &[], &mut aggs, true)?;
        }
        if self.group_by.is_empty() {
            sealdb_planner::core::explain::record_scalar_agg_input_rows(self.stream_input_rows);
        }
        Ok(())
    }

    fn write_partition(
        &mut self,
        files: &mut [DataInDiskByRows],
        input_schema: &[String],
        row: &[Datum],
    ) -> Result<()> {
        let group_by = self.group_by.clone();
        let keys = group_by
            .iter()
            .map(|expr| self.eval(expr, input_schema, row))
            .collect::<Result<Vec<_>>>()?;
        add_to_partition(files, &keys, row)
    }

    fn aggregate_rows(
        &mut self,
        input_schema: &[String],
        rows: Vec<Vec<Datum>>,
        emit_empty_scalar: bool,
    ) -> Result<()> {
        let mut state = AggState::new();
        for row in &rows {
            self.feed_row(&mut state, input_schema, row)?;
        }
        self.flush_agg_state(state, emit_empty_scalar)
    }

    /// Feed one input row into the persistent grouping state.
    fn feed_row(
        &mut self,
        state: &mut AggState,
        input_schema: &[String],
        row: &[Datum],
    ) -> Result<()> {
        let group_by = self.group_by.clone();
        let any_exprs = self.any_exprs.clone();
        let agg_inputs = self.agg_inputs.clone();
        let agg_collations = self.agg_collations.clone();
        let base_keys = group_by
            .iter()
            .map(|expr| self.eval(expr, input_schema, row))
            .collect::<Result<Vec<_>>>()?;
        let inputs: Vec<Vec<Datum>> = agg_inputs
            .iter()
            .map(|exprs| {
                exprs
                    .iter()
                    .map(|expr| self.eval(expr, input_schema, row))
                    .collect::<Result<Vec<_>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        // `WITH ROLLUP` feeds every row into each of the `rollup_levels + 1`
        // grouping sets; a leading level prefix keeps equal-looking keys from
        // different levels (`(NULL)`, `(1, NULL)`) in separate groups.
        let levels = self.rollup_levels + 1;
        for level in 0..levels {
            let mut keys = base_keys.clone();
            for key in keys.iter_mut().rev().take(level) {
                *key = Datum::Null;
            }
            let map_key =
                encode_group_level_key(level, &keys, &self.group_collations, self.rollup_levels);
            let idx = if let Some(&idx) = state.group_index.get(&map_key) {
                idx
            } else {
                let any_vals = any_exprs
                    .iter()
                    .map(|expr| {
                        // SELECT-list subqueries are evaluated once the
                        // group's aggregate results are finalized below, so
                        // they can reference hidden correlated aggregates.
                        if expr.has_subquery() {
                            Ok(Datum::Null)
                        } else {
                            self.eval(expr, input_schema, row)
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                let idx = state.groups.len();
                state.groups.push(GroupState {
                    keys,
                    first_keys: base_keys.clone(),
                    any_vals,
                    aggs: self
                        .agg_specs
                        .iter()
                        .zip(agg_collations.iter())
                        .map(|(spec, collations)| build_agg_func(spec, collations))
                        .collect::<Result<Vec<_>>>()?,
                });
                state.group_index.insert(map_key, idx);
                idx
            };
            let group = &mut state.groups[idx];
            for (values, agg) in inputs.iter().zip(group.aggs.iter_mut()) {
                agg.update_row(values)?;
            }
        }
        Ok(())
    }

    /// Finalize grouped rows into the output buffer, preserving first-seen
    /// group order.
    fn flush_agg_state(&mut self, state: AggState, emit_empty_scalar: bool) -> Result<()> {
        if state.groups.is_empty() {
            if emit_empty_scalar && self.group_by.is_empty() {
                let mut aggs = self
                    .agg_specs
                    .iter()
                    .zip(self.agg_collations.iter())
                    .map(|(spec, collations)| build_agg_func(spec, collations))
                    .collect::<Result<Vec<_>>>()?;
                self.push_group(&[], &[], &[], &mut aggs, true)?;
            }
            return Ok(());
        }
        for group in state.groups {
            let GroupState {
                keys,
                first_keys,
                any_vals,
                mut aggs,
            } = group;
            self.push_group(&keys, &first_keys, &any_vals, &mut aggs, false)?;
        }
        Ok(())
    }

    /// Stream a single finished spill partition through the grouping state.
    fn aggregate_partition_file(
        &mut self,
        file: &mut DataInDiskByRows,
        input_schema: &[String],
    ) -> Result<()> {
        let mut state = AggState::new();
        while let Some(row) = file.next_row()? {
            self.feed_row(&mut state, input_schema, &row)?;
        }
        self.flush_agg_state(state, false)
    }

    /// Aggregate finished spill partitions. Partitions larger than `mem_limit`
    /// are re-partitioned into `SPILL_PARTITION_NUM` sub-partitions (recursive
    /// multi-round spill, bounded by `MAX_AGG_SPILL_ROUNDS`); recursion stops
    /// early when all rows hash to one sub-partition since another round
    /// cannot shrink it.
    fn aggregate_finished_partitions(
        &mut self,
        mut files: Vec<DataInDiskByRows>,
        input_schema: &[String],
        depth: usize,
    ) -> Result<()> {
        for file in &mut files {
            if file.is_empty() {
                continue;
            }
            if file.len() > self.mem_limit && depth < MAX_AGG_SPILL_ROUNDS {
                let mut sub = new_partitions()?;
                while let Some(row) = file.next_row()? {
                    self.write_partition(&mut sub, input_schema, &row)?;
                }
                for sub_file in &mut sub {
                    sub_file.finish_write()?;
                }
                let non_empty = sub.iter().filter(|f| !f.is_empty()).count();
                if non_empty <= 1 {
                    for sub_file in &mut sub {
                        if !sub_file.is_empty() {
                            self.aggregate_partition_file(sub_file, input_schema)?;
                        }
                    }
                } else {
                    self.aggregate_finished_partitions(sub, input_schema, depth + 1)?;
                }
            } else {
                self.aggregate_partition_file(file, input_schema)?;
            }
        }
        Ok(())
    }

    fn push_group(
        &mut self,
        keys: &[Datum],
        first_keys: &[Datum],
        any_vals: &[Datum],
        aggs: &mut [Box<dyn crate::aggfuncs::AggFunc>],
        empty_input: bool,
    ) -> Result<()> {
        let full = self.finish_row(keys, first_keys, any_vals, aggs, empty_input)?;
        if let Some(having) = self.having.clone() {
            // HAVING may reference a group-by column (or an equivalent grouped
            // expression) that the select list does not project, e.g.
            // `SELECT a FROM t GROUP BY a, b HAVING b = 1`: the group key still
            // holds the value, so resolve it against the key rather than failing
            // with "Unknown column 'b' in 'where clause'".
            let mut schema = self.filter_schema.clone();
            let mut row = full[..schema.len().min(full.len())].to_vec();
            for (idx, group) in self.group_by.iter().enumerate() {
                let name = schema_expr_name(group);
                let value = keys.get(idx).cloned().unwrap_or(Datum::Null);
                // A group key shadows a same-named SELECT output: `select c1 as
                // c2 … group by c2 having c2 = 2` filters on the base `c2`
                // column, not on the projected alias.
                if let Some(pos) = schema.iter().position(|c| c.eq_ignore_ascii_case(&name)) {
                    row[pos] = value;
                    continue;
                }
                schema.push(name);
                row.push(value);
            }
            for (idx, expr) in self.any_exprs.iter().enumerate() {
                let name = schema_expr_name(expr);
                if schema.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
                    continue;
                }
                schema.push(name);
                row.push(any_vals.get(idx).cloned().unwrap_or(Datum::Null));
            }
            if !self.eval_bool(&having, &schema, &row)? {
                return Ok(());
            }
        }
        let visible = full.len().saturating_sub(self.extra_aggs);
        self.rows.push(full[..visible].to_vec());
        Ok(())
    }

    fn finish_row(
        &mut self,
        keys: &[Datum],
        first_keys: &[Datum],
        any_vals: &[Datum],
        aggs: &mut [Box<dyn crate::aggfuncs::AggFunc>],
        empty_input: bool,
    ) -> Result<Vec<Datum>> {
        let finals: Vec<Datum> = aggs
            .iter_mut()
            .map(|agg| agg.finalize())
            .collect::<Result<Vec<_>>>()?;
        let outputs = self.outputs.clone();
        let any_exprs = self.any_exprs.clone();
        let output_schema = self.schema.clone();
        // Shared schema/row used for SELECT-list subqueries: the group's full
        // output (including hidden correlated-aggregate columns), group keys
        // and aggregate results, so a subquery can resolve them as outer refs.
        let eval_schema = output_schema.clone();
        let mut out_row = Vec::with_capacity(output_schema.len());
        let mut deferred: Vec<(usize, ExprNode)> = Vec::new();
        for (i, item) in outputs.iter().enumerate() {
            let value = match item {
                OutputItem::Group(idx) => keys.get(*idx).cloned().unwrap_or(Datum::Null),
                OutputItem::Agg(idx) => finals.get(*idx).cloned().unwrap_or(Datum::Null),
                OutputItem::Const(d) => d.clone(),
                // Expanded away in `expand_stars` before any row is produced.
                OutputItem::Star(_) => Datum::Null,
                OutputItem::Any(idx) => {
                    let expr = any_exprs.get(*idx);
                    if expr.is_some_and(|e| e.has_subquery()) {
                        deferred.push((i, expr.unwrap().clone()));
                        Datum::Null
                    } else if self.rollup_levels > 0
                        && let Some(expr) = expr
                        && let Some(substituted) = substitute_group_keys(expr, &self.group_by, keys)
                    {
                        eval_expr_with_row(&substituted, &[], &[])?
                    } else {
                        any_vals.get(*idx).cloned().unwrap_or(Datum::Null)
                    }
                }
                OutputItem::Expr(expr) => {
                    let mut schema = Vec::with_capacity(self.group_by.len() + self.agg_specs.len());
                    let mut row = Vec::with_capacity(schema.capacity());
                    for (idx, group) in self.group_by.iter().enumerate() {
                        schema.push(restore_expr(group));
                        row.push(keys.get(idx).cloned().unwrap_or(Datum::Null));
                    }
                    for (idx, spec) in self.agg_specs.iter().enumerate() {
                        let name = restore_expr(&ExprNode::Func(spec.clone()));
                        let value = finals.get(idx).cloned().unwrap_or(Datum::Null);
                        schema.push(name.clone());
                        row.push(value.clone());
                        // `GROUP_CONCAT` arguments are qualified with their
                        // source table for warning labels, while a nested
                        // aggregate rewritten out of a SELECT expression still
                        // carries the unqualified spelling. Register that form
                        // too so `upper(group_concat(distinct value))` binds.
                        let bare = bare_agg_restore(spec);
                        if !bare.eq_ignore_ascii_case(&name)
                            && !schema[..schema.len() - 1]
                                .iter()
                                .any(|n| n.eq_ignore_ascii_case(&bare))
                        {
                            schema.push(bare);
                            row.push(value);
                        }
                    }
                    eval_expr_with_row(expr, &schema, &row)?
                }
            };
            out_row.push(value);
        }
        // Extend only the evaluation context (not the output row) with group
        // keys / aggregate expression names a subquery may reference.
        let mut eval_schema = eval_schema;
        let mut eval_row: Vec<Datum> = out_row.iter().take(eval_schema.len()).cloned().collect();
        if eval_row.len() < eval_schema.len() {
            eval_row.resize(eval_schema.len(), Datum::Null);
        }
        for (idx, group) in self.group_by.iter().enumerate() {
            let name = restore_expr(group);
            if !eval_schema.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
                eval_schema.push(name);
                // A correlated subquery references the source column, which
                // TiDB exposes as `firstrow(col)` on rolled-up rows rather
                // than the nullified grouping key.
                eval_row.push(
                    first_keys
                        .get(idx)
                        .or_else(|| keys.get(idx))
                        .cloned()
                        .unwrap_or(Datum::Null),
                );
            }
        }
        for (idx, spec) in self.agg_specs.iter().enumerate() {
            let name = restore_expr(&ExprNode::Func(spec.clone()));
            let value = finals.get(idx).cloned().unwrap_or(Datum::Null);
            if !eval_schema.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
                eval_schema.push(name.clone());
                eval_row.push(value.clone());
            }
            let bare = bare_agg_restore(spec);
            if !bare.eq_ignore_ascii_case(&name)
                && !eval_schema.iter().any(|c| c.eq_ignore_ascii_case(&bare))
            {
                eval_schema.push(bare);
                eval_row.push(value);
            }
        }
        for (i, expr) in deferred {
            // A scalar aggregate over zero input rows still emits its one
            // aggregate row, but a correlated select-list subquery has no outer
            // row to evaluate against: MySQL/TiDB report NULL instead of
            // re-running the subquery with NULL outer references.
            if empty_input
                && self
                    .subquery
                    .as_ref()
                    .is_some_and(|ctx| ctx.references_outer(&expr))
            {
                if i < out_row.len() {
                    out_row[i] = Datum::Null;
                }
                if i < eval_row.len() {
                    eval_row[i] = Datum::Null;
                }
                continue;
            }
            let value = match self.subquery.as_mut() {
                Some(ctx) => ctx.eval(&expr, &eval_schema, &eval_row)?,
                None => eval_expr_with_row(&expr, &eval_schema, &eval_row)?,
            };
            if i < out_row.len() {
                out_row[i] = value.clone();
            }
            if i < eval_row.len() {
                eval_row[i] = value;
            }
        }
        Ok(out_row)
    }
}

/// Star select item: `Some(None)` for `*`, `Some(Some(t))` for `t.*`.
fn star_table(expr: &ExprNode) -> Option<Option<String>> {
    match expr {
        ExprNode::Value(v) if matches!(&v.datum, Datum::Bytes(b) if b == b"*") => Some(None),
        ExprNode::Column(col) if col.name == "*" => Some(col.table.clone()),
        _ => None,
    }
}

/// Expand a star select against the child's output columns. Qualified schema
/// names (`dbg.t.a`) become the bare column when unambiguous so the header
/// matches TiDB (`a`), and the value binds through the child row.
fn expand_star_fields(schema: &[String], table: Option<&str>) -> Vec<(ExprNode, String)> {
    let all_visible: Vec<&String> = schema
        .iter()
        .filter(|name| !name.starts_with('\u{1}'))
        .collect();
    // `t.*` expands only that table's columns. Child schemas carry
    // `db.table.col` names; a bare schema has no owner to filter on.
    let visible: Vec<&String> = all_visible
        .iter()
        .copied()
        .filter(|name| match table {
            Some(table) => match name.rsplit_once('.') {
                Some((owner, _)) => owner
                    .rsplit('.')
                    .next()
                    .is_some_and(|last| last.eq_ignore_ascii_case(table)),
                None => true,
            },
            None => true,
        })
        .collect();
    let bare = |name: &str| name.rsplit('.').next().unwrap_or(name).to_string();
    visible
        .iter()
        .map(|name| {
            let base = bare(name);
            // Disambiguate against the *whole* child schema: `t.*` on a join
            // still feeds `t.a`/`x.a` into the row evaluator, where a bare `a`
            // is ambiguous.
            let unique = all_visible
                .iter()
                .filter(|other| bare(other).eq_ignore_ascii_case(&base))
                .count()
                == 1;
            let reference = if unique {
                base.clone()
            } else {
                (*name).clone()
            };
            let col = ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: None,
                name: reference,
            };
            (ExprNode::Column(col), base)
        })
        .collect()
}

fn collect_aggs(expr: &ExprNode) -> Vec<FuncCallExpr> {
    let mut out = Vec::new();
    walk_aggs(expr, &mut out);
    out
}

/// Restore an aggregate call as written without the source-table qualifier
/// that the aggregate executor adds to a single-table `GROUP_CONCAT` argument.
fn bare_agg_restore(spec: &FuncCallExpr) -> String {
    let mut bare = spec.clone();
    if let Some(ExprNode::Column(col)) = bare.args.first_mut() {
        col.schema = None;
        col.table = None;
    }
    restore_expr(&ExprNode::Func(bare))
}

fn walk_aggs(expr: &ExprNode, out: &mut Vec<FuncCallExpr>) {
    match expr {
        ExprNode::Func(func) if is_agg_name(&func.name) => out.push(func.clone()),
        ExprNode::Func(func) => func.args.iter().for_each(|arg| walk_aggs(arg, out)),
        ExprNode::Binary(bin) => {
            walk_aggs(&bin.left, out);
            walk_aggs(&bin.right, out);
        }
        ExprNode::Unary(unary) => walk_aggs(&unary.expr, out),
        ExprNode::Cast(cast) => walk_aggs(&cast.expr, out),
        ExprNode::InList(list) => {
            walk_aggs(&list.expr, out);
            list.list.iter().for_each(|item| walk_aggs(item, out));
        }
        ExprNode::Between(between) => {
            walk_aggs(&between.expr, out);
            walk_aggs(&between.low, out);
            walk_aggs(&between.high, out);
        }
        ExprNode::Like(like) => {
            walk_aggs(&like.expr, out);
            walk_aggs(&like.pattern, out);
        }
        ExprNode::IsNull(is_null) => walk_aggs(&is_null.expr, out),
        ExprNode::QuantifiedCmp(cmp) => walk_aggs(&cmp.expr, out),
        // HAVING row constructors compare aggregates against a subquery.
        ExprNode::InSubquery(sub) => walk_aggs(&sub.expr, out),
        ExprNode::Row(row) => row.exprs.iter().for_each(|item| walk_aggs(item, out)),
        ExprNode::Case(case) => {
            if let Some(operand) = &case.operand {
                walk_aggs(operand, out);
            }
            for (when, then) in &case.when_then {
                walk_aggs(when, out);
                walk_aggs(then, out);
            }
            if let Some(else_expr) = &case.else_expr {
                walk_aggs(else_expr, out);
            }
        }
        _ => {}
    }
}

/// Name a SELECT-list field is exposed under by the aggregate executor: an
/// explicit alias wins, a bare column keeps its column name, otherwise
/// `field.Text()` (`orig_text`) without comments/backticks. HAVING aggregate
/// references resolve through this so they match the aggregate's schema.
pub(crate) fn select_field_schema_name(field: &sealdb_parser::ast::SelectField) -> String {
    field
        .as_name
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match &field.expr {
            ExprNode::Column(col) => col.name.clone(),
            // Literals and expressions use TiDB's projection field naming
            // (orig_text when captured, otherwise bare identifiers without
            // backticks — e.g. set-operation arms).
            _ => crate::builder::field_output_name(field),
        })
}

/// MySQL resolves `GROUP_CONCAT(... ORDER BY n)` ordinals against the
/// aggregate's own argument list (`ORDER BY 3` with two arguments is 1054),
/// not the SELECT list.
fn resolve_agg_order_by(spec: &FuncCallExpr) -> Result<FuncCallExpr> {
    if spec.order_by.is_empty() {
        return Ok(spec.clone());
    }
    let mut resolved = spec.clone();
    for (expr, _) in &mut resolved.order_by {
        let ordinal = match expr {
            ExprNode::Value(value) => match &value.datum {
                Datum::I64(n) if *n > 0 => Some(*n as usize),
                Datum::U64(n) if *n > 0 => Some(*n as usize),
                _ => None,
            },
            _ => None,
        };
        let Some(ordinal) = ordinal else { continue };
        if ordinal > spec.args.len() {
            // TiDB's `aggOrderByResolver` reports the ordinal's source text:
            // a `?` marker keeps printing `?`, a literal prints its value.
            let shown = if sealdb_expression::agg_order_by_param() {
                "?".to_string()
            } else {
                ordinal.to_string()
            };
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_BAD_FIELD,
                format!("Unknown column '{shown}' in 'order clause'"),
            ));
        }
        *expr = spec.args[ordinal - 1].clone();
    }
    Ok(resolved)
}

fn rewrite_group_by_alias(
    expr: &ExprNode,
    select: &SelectStmt,
    child_schema: &[String],
) -> ExprNode {
    match expr {
        ExprNode::Column(col) if col.table.is_none() => {
            // A real column of the FROM clause shadows the alias (MySQL
            // resolves GROUP BY names against the table first).
            if schema_has_column(child_schema, &col.name) {
                return expr.clone();
            }
            if let Some(field) = select.fields.iter().find(|f| {
                f.as_name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&col.name))
            }) {
                return field.expr.clone();
            }
            expr.clone()
        }
        other => other.clone(),
    }
}

/// Does `schema` (qualified `t.c` or bare `c`) contain a column named `name`?
fn schema_has_column(schema: &[String], name: &str) -> bool {
    schema.iter().any(|entry| {
        entry.eq_ignore_ascii_case(name)
            || entry
                .rsplit_once('.')
                .is_some_and(|(_, bare)| bare.eq_ignore_ascii_case(name))
    })
}

/// Expand a HAVING aggregate argument that names a SELECT alias instead of a
/// child column: `having sum(a) = 1` with `c1 as a` sums `c1`. Names the child
/// schema knows stay untouched (the aggregate reads the base column).
fn resolve_having_agg_args(
    expr: &ExprNode,
    select: &SelectStmt,
    child_schema: &[String],
) -> ExprNode {
    use sealdb_parser::ast::expressions::{
        BinaryOpExpr, FuncCastExpr, IsNullExpr, PatternLikeExpr, UnaryOpExpr,
    };
    let recurse = |child: &ExprNode| resolve_having_agg_args(child, select, child_schema);
    match expr {
        ExprNode::Func(func) if is_agg_name(&func.name) => {
            let mut out = func.clone();
            out.args = func
                .args
                .iter()
                .map(|arg| resolve_aliased_columns(arg, select, child_schema))
                .collect();
            out.order_by = func
                .order_by
                .iter()
                .map(|(key, desc)| (resolve_aliased_columns(key, select, child_schema), *desc))
                .collect();
            ExprNode::Func(out)
        }
        ExprNode::Binary(binary) => ExprNode::Binary(BinaryOpExpr {
            op: binary.op,
            left: Box::new(recurse(&binary.left)),
            right: Box::new(recurse(&binary.right)),
            single_cnf_item: binary.single_cnf_item,
        }),
        ExprNode::Unary(unary) => ExprNode::Unary(UnaryOpExpr {
            op: unary.op,
            expr: Box::new(recurse(&unary.expr)),
        }),
        ExprNode::Func(func) => {
            let mut out = func.clone();
            out.args = func.args.iter().map(recurse).collect();
            ExprNode::Func(out)
        }
        ExprNode::Cast(cast) => ExprNode::Cast(FuncCastExpr {
            expr: Box::new(recurse(&cast.expr)),
            target: cast.target.clone(),
            json: cast.json,
        }),
        ExprNode::InList(list) => ExprNode::InList(sealdb_parser::ast::expressions::InListExpr {
            expr: Box::new(recurse(&list.expr)),
            not: list.not,
            list: list.list.iter().map(recurse).collect(),
        }),
        ExprNode::Between(between) => {
            ExprNode::Between(sealdb_parser::ast::expressions::BetweenExpr {
                expr: Box::new(recurse(&between.expr)),
                not: between.not,
                low: Box::new(recurse(&between.low)),
                high: Box::new(recurse(&between.high)),
            })
        }
        ExprNode::Like(like) => ExprNode::Like(PatternLikeExpr {
            expr: Box::new(recurse(&like.expr)),
            not: like.not,
            pattern: Box::new(recurse(&like.pattern)),
            ci: like.ci,
        }),
        ExprNode::IsNull(is_null) => ExprNode::IsNull(IsNullExpr {
            expr: Box::new(recurse(&is_null.expr)),
            not: is_null.not,
        }),
        other => other.clone(),
    }
}

/// Replace bare column names that the child schema lacks with the matching
/// SELECT-list expression.
fn resolve_aliased_columns(
    expr: &ExprNode,
    select: &SelectStmt,
    child_schema: &[String],
) -> ExprNode {
    if let ExprNode::Column(col) = expr
        && col.table.is_none()
        && !schema_has_column(child_schema, &col.name)
        && let Some(field) = select.fields.iter().find(|f| {
            f.as_name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(&col.name))
        })
    {
        return field.expr.clone();
    }
    expr.clone()
}

pub(crate) fn rewrite_having(expr: &ExprNode, select: &SelectStmt) -> ExprNode {
    match expr {
        ExprNode::Func(func) if is_agg_name(&func.name) => {
            let restored = restore_expr(expr);
            // Resolve to the SELECT-list output name: the aggregate executor
            // exposes the projected aggregate under that name (`sum(profit)`
            // spelled as written, not the backticked restore text).
            let name = select
                .fields
                .iter()
                .find(|field| restore_expr(&field.expr).eq_ignore_ascii_case(&restored))
                .map(select_field_schema_name)
                .unwrap_or(restored);
            ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: None,
                name,
            })
        }
        ExprNode::Binary(bin) => ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
            op: bin.op,
            left: Box::new(rewrite_having(&bin.left, select)),
            right: Box::new(rewrite_having(&bin.right, select)),
            single_cnf_item: false,
        }),
        ExprNode::Unary(unary) => ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
            op: unary.op,
            expr: Box::new(rewrite_having(&unary.expr, select)),
        }),
        ExprNode::Cast(cast) => ExprNode::Cast(sealdb_parser::ast::expressions::FuncCastExpr {
            expr: Box::new(rewrite_having(&cast.expr, select)),
            target: cast.target.clone(),
            json: cast.json,
        }),
        ExprNode::InList(list) => ExprNode::InList(sealdb_parser::ast::expressions::InListExpr {
            expr: Box::new(rewrite_having(&list.expr, select)),
            not: list.not,
            list: list
                .list
                .iter()
                .map(|item| rewrite_having(item, select))
                .collect(),
        }),
        ExprNode::Between(between) => {
            ExprNode::Between(sealdb_parser::ast::expressions::BetweenExpr {
                expr: Box::new(rewrite_having(&between.expr, select)),
                not: between.not,
                low: Box::new(rewrite_having(&between.low, select)),
                high: Box::new(rewrite_having(&between.high, select)),
            })
        }
        ExprNode::Like(like) => ExprNode::Like(sealdb_parser::ast::expressions::PatternLikeExpr {
            expr: Box::new(rewrite_having(&like.expr, select)),
            not: like.not,
            pattern: Box::new(rewrite_having(&like.pattern, select)),
            ci: like.ci,
        }),
        ExprNode::IsNull(is_null) => {
            ExprNode::IsNull(sealdb_parser::ast::expressions::IsNullExpr {
                expr: Box::new(rewrite_having(&is_null.expr, select)),
                not: is_null.not,
            })
        }
        ExprNode::Func(func) => ExprNode::Func(FuncCallExpr {
            name: func.name.clone(),
            args: func
                .args
                .iter()
                .map(|arg| rewrite_having(arg, select))
                .collect(),
            distinct: func.distinct,
            order_by: Vec::new(),
            separator: None,
        }),
        ExprNode::QuantifiedCmp(cmp) => {
            ExprNode::QuantifiedCmp(sealdb_parser::ast::expressions::QuantifiedCmpExpr {
                expr: Box::new(rewrite_having(&cmp.expr, select)),
                op: cmp.op,
                all: cmp.all,
                query: cmp.query.clone(),
            })
        }
        // HAVING subqueries compare aggregates: `(a, count(1)) IN (SELECT …)`
        // resolves `count(1)` to the aggregate output column the filter schema
        // exposes, then the subquery is materialized per group.
        ExprNode::InSubquery(sub) => ExprNode::InSubquery(InSubqueryExpr {
            expr: Box::new(rewrite_having(&sub.expr, select)),
            not: sub.not,
            query: sub.query.clone(),
            all_ne: sub.all_ne,
        }),
        ExprNode::Row(row) => ExprNode::Row(RowExpr {
            exprs: row
                .exprs
                .iter()
                .map(|item| rewrite_having(item, select))
                .collect(),
        }),
        ExprNode::Case(case) => ExprNode::Case(sealdb_parser::ast::expressions::CaseExpr {
            operand: case
                .operand
                .as_ref()
                .map(|e| Box::new(rewrite_having(e, select))),
            when_then: case
                .when_then
                .iter()
                .map(|(w, t)| (rewrite_having(w, select), rewrite_having(t, select)))
                .collect(),
            else_expr: case
                .else_expr
                .as_ref()
                .map(|e| Box::new(rewrite_having(e, select))),
        }),
        other => other.clone(),
    }
}

fn restore_expr(expr: &ExprNode) -> String {
    let mut ctx = RestoreCtx::new();
    let _ = expr.restore(&mut ctx);
    ctx.into_string()
}

/// Substitute every grouping-column reference in `expr` with its (possibly
/// rolled-up `NULL`) key value, so expressions over group keys follow the
/// grand-total row. Returns `None` when a column cannot be resolved.
fn substitute_group_keys(
    expr: &ExprNode,
    group_by: &[ExprNode],
    keys: &[Datum],
) -> Option<ExprNode> {
    fn subst(expr: &ExprNode, group_by: &[ExprNode], keys: &[Datum]) -> ExprNode {
        match expr {
            ExprNode::Column(col) => {
                for (i, group) in group_by.iter().enumerate() {
                    if let ExprNode::Column(gcol) = group
                        && gcol.name.eq_ignore_ascii_case(&col.name)
                        && (gcol.table.is_none()
                            || col.table.is_none()
                            || gcol.table.as_deref().is_some_and(|t| {
                                col.table
                                    .as_deref()
                                    .is_some_and(|c| t.eq_ignore_ascii_case(c))
                            }))
                    {
                        return ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
                            datum: keys.get(i).cloned().unwrap_or(Datum::Null),
                        });
                    }
                }
                expr.clone()
            }
            ExprNode::Func(func) => ExprNode::Func(FuncCallExpr {
                name: func.name.clone(),
                args: func
                    .args
                    .iter()
                    .map(|arg| subst(arg, group_by, keys))
                    .collect(),
                distinct: func.distinct,
                order_by: Vec::new(),
                separator: None,
            }),
            ExprNode::Binary(bin) => {
                ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
                    op: bin.op,
                    left: Box::new(subst(&bin.left, group_by, keys)),
                    right: Box::new(subst(&bin.right, group_by, keys)),
                    single_cnf_item: false,
                })
            }
            ExprNode::Unary(unary) => {
                ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
                    op: unary.op,
                    expr: Box::new(subst(&unary.expr, group_by, keys)),
                })
            }
            ExprNode::Cast(cast) => ExprNode::Cast(sealdb_parser::ast::expressions::FuncCastExpr {
                expr: Box::new(subst(&cast.expr, group_by, keys)),
                target: cast.target.clone(),
                json: cast.json,
            }),
            other => other.clone(),
        }
    }

    let out = subst(expr, group_by, keys);
    out.referenced_columns().is_empty().then_some(out)
}

/// Name an expression is exposed under in the HAVING filter schema. A bare
/// column keeps its unquoted name: `restore_expr` backticks identifiers, which
/// would not bind against the executor's plain column schema.
fn schema_expr_name(expr: &ExprNode) -> String {
    match expr {
        ExprNode::Column(col) => col.name.clone(),
        other => restore_expr(other),
    }
}

fn encode_group_key(keys: &[Datum], collations: &[CollateMode]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, d) in keys.iter().enumerate() {
        match (d, collations.get(i)) {
            // HashAgg groups on the collation sort key (`collator.Key`), which
            // also trims trailing spaces under PAD SPACE collations; the key
            // bytes are length-prefixed so concatenated keys stay unambiguous.
            (Datum::Bytes(bytes), Some(mode)) => {
                let key = key_bytes(*mode, bytes);
                let key = key.as_deref().unwrap_or(bytes);
                out.push(b's');
                out.extend_from_slice(&(key.len() as u64).to_le_bytes());
                out.extend_from_slice(key);
            }
            // ENUM/SET groups order by the member ordinal: TiDB's StreamAgg
            // reads an index in key order (the key holds the ordinal), while
            // the label text would put `ENUM('a','','b')` member `'b'` first.
            (Datum::Enum(e), _) => {
                out.push(b'e');
                out.extend_from_slice(&e.number.to_le_bytes());
            }
            // SQL value types stay distinct groups (`I64(1)` vs `U64(1)` vs
            // `Year(1)`), matching the previous per-variant rendering without
            // formatting every key into a Debug string.
            (Datum::Null, _) => out.push(0),
            (Datum::Bool(v), _) => {
                out.push(1);
                out.push(u8::from(*v));
            }
            (Datum::I64(v), _) => {
                out.push(2);
                out.extend_from_slice(&v.to_le_bytes());
            }
            (Datum::U64(v), _) => {
                out.push(3);
                out.extend_from_slice(&v.to_le_bytes());
            }
            (Datum::F64(v), _) => {
                out.push(4);
                // Rust's Debug prints every NaN as `NaN`; normalize the
                // payload so all NaNs share one group like before.
                let bits = if v.is_nan() {
                    f64::NAN.to_bits()
                } else {
                    v.to_bits()
                };
                out.extend_from_slice(&bits.to_le_bytes());
            }
            (Datum::Year(v), _) => {
                out.push(5);
                out.extend_from_slice(&v.to_le_bytes());
            }
            (Datum::Bytes(bytes), None) => {
                out.push(6);
                out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                out.extend_from_slice(bytes);
            }
            (Datum::Bit(bytes), _) => {
                out.push(7);
                out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                out.extend_from_slice(bytes);
            }
            (Datum::Decimal(d), _) => {
                out.push(8);
                let text = format!("{d:?}");
                out.extend_from_slice(&(text.len() as u64).to_le_bytes());
                out.extend_from_slice(text.as_bytes());
            }
            (Datum::Time(t), _) => {
                out.push(9);
                let text = format!("{t:?}");
                out.extend_from_slice(&(text.len() as u64).to_le_bytes());
                out.extend_from_slice(text.as_bytes());
            }
        }
    }
    out
}

/// Grouping map key including the `WITH ROLLUP` level prefix: equal base keys
/// at different rollup levels (`(NULL)` vs `(1, NULL)`) stay separate groups.
fn encode_group_level_key(
    level: usize,
    keys: &[Datum],
    collations: &[CollateMode],
    rollup_levels: usize,
) -> Vec<u8> {
    let base = encode_group_key(keys, collations);
    if rollup_levels == 0 {
        return base;
    }
    let mut out = Vec::with_capacity(std::mem::size_of::<usize>() + base.len());
    out.extend_from_slice(&(level as u64).to_le_bytes());
    out.extend_from_slice(&base);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::exec::{Executor, VecExec};
    use sealdb_parser::Parser;
    use sealdb_types::Datum;

    fn grouped_select() -> SelectStmt {
        let stmt = Parser::new()
            .parse_one_stmt("SELECT name, COUNT(*) FROM t GROUP BY name")
            .unwrap();
        stmt.as_select().cloned().unwrap()
    }

    /// `ORDER BY` columns are appended to the output schema after
    /// construction (`with_order_columns`), so expanding a `*` field must not
    /// assume `schema.len()` still marks where the select-list names end.
    #[test]
    fn test_hash_agg_star_with_order_columns_open() {
        let stmt = Parser::new()
            .parse_one_stmt("SELECT *, COUNT(*) FROM t GROUP BY name ORDER BY id")
            .unwrap();
        let select = stmt.as_select().cloned().unwrap();
        let schema = vec!["id".to_string(), "name".to_string()];
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"a".to_vec())],
        ];
        let mut agg = HashAggExec::new(&select, Box::new(VecExec::new(schema, rows)))
            .unwrap()
            .with_order_columns(&["id".to_string()]);
        agg.open().unwrap();
        let chunk = agg.next().unwrap().unwrap();
        assert_eq!(chunk.num_rows(), 1, "one group for name = 'a'");
    }

    #[test]
    fn test_hash_agg_spill_matches_in_memory() {
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(4), Datum::Bytes(b"b".to_vec())],
        ];
        let schema = vec!["id".to_string(), "name".to_string()];
        let select = grouped_select();
        let mut mem = HashAggExec::new(
            &select,
            Box::new(VecExec::new(schema.clone(), rows.clone())),
        )
        .unwrap()
        .with_mem_limit(usize::MAX);
        mem.open().unwrap();
        let mem_chunk = mem.next().unwrap().unwrap();
        let mut spilled = HashAggExec::new(&select, Box::new(VecExec::new(schema, rows)))
            .unwrap()
            .with_mem_limit(1);
        spilled.open().unwrap();
        let spilled_chunk = spilled.next().unwrap().unwrap();
        assert!(spilled.spilled());
        let mut mem_rows = (0..mem_chunk.num_rows())
            .map(|i| mem_chunk.get_row(i))
            .collect::<Vec<_>>();
        let mut spilled_rows = (0..spilled_chunk.num_rows())
            .map(|i| spilled_chunk.get_row(i))
            .collect::<Vec<_>>();
        mem_rows.sort_by(|a, b| a[0].compare(&b[0]));
        spilled_rows.sort_by(|a, b| a[0].compare(&b[0]));
        assert_eq!(mem_rows, spilled_rows);
        assert_eq!(mem_rows.len(), 2);
    }

    #[test]
    fn test_hash_agg_recursive_spill_matches_in_memory() {
        // 12 groups x 3 rows; `with_mem_limit(2)` forces the initial spill to
        // partition files that still exceed the limit and must be re-partitioned
        // recursively before streaming aggregation.
        let mut rows = Vec::new();
        for g in 0..12i64 {
            for _ in 0..3 {
                rows.push(vec![
                    Datum::I64(g),
                    Datum::Bytes(format!("g{g}").into_bytes()),
                ]);
            }
        }
        let schema = vec!["id".to_string(), "name".to_string()];
        let select = grouped_select();
        let mut mem = HashAggExec::new(
            &select,
            Box::new(VecExec::new(schema.clone(), rows.clone())),
        )
        .unwrap()
        .with_mem_limit(usize::MAX);
        mem.open().unwrap();
        let mem_chunk = mem.next().unwrap().unwrap();
        let mut spilled = HashAggExec::new(&select, Box::new(VecExec::new(schema, rows)))
            .unwrap()
            .with_mem_limit(2);
        spilled.open().unwrap();
        let spilled_chunk = spilled.next().unwrap().unwrap();
        assert!(spilled.spilled());
        let mut mem_rows = (0..mem_chunk.num_rows())
            .map(|i| mem_chunk.get_row(i))
            .collect::<Vec<_>>();
        let mut spilled_rows = (0..spilled_chunk.num_rows())
            .map(|i| spilled_chunk.get_row(i))
            .collect::<Vec<_>>();
        mem_rows.sort_by(|a, b| a[0].compare(&b[0]));
        spilled_rows.sort_by(|a, b| a[0].compare(&b[0]));
        assert_eq!(mem_rows.len(), 12);
        assert_eq!(mem_rows, spilled_rows);
        assert!(mem_rows.iter().all(|r| r.len() == 2));
    }

    #[test]
    fn test_group_key_distinguishes_types_and_folds_collations() {
        let i64_key = encode_group_key(&[Datum::I64(1)], &[]);
        let u64_key = encode_group_key(&[Datum::U64(1)], &[]);
        assert_ne!(i64_key, u64_key);
        assert_eq!(
            encode_group_key(&[Datum::F64(1.0)], &[]),
            encode_group_key(&[Datum::F64(1.0)], &[])
        );
        let ci = [CollateMode::GeneralCi];
        assert_eq!(
            encode_group_key(&[Datum::Bytes(b"ABC".to_vec())], &ci),
            encode_group_key(&[Datum::Bytes(b"abc".to_vec())], &ci)
        );
        assert_ne!(
            encode_group_key(&[Datum::Bytes(b"ABC".to_vec())], &[CollateMode::Bin]),
            encode_group_key(&[Datum::Bytes(b"abc".to_vec())], &[CollateMode::Bin])
        );
    }
}
