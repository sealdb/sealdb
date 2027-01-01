// core path: left-deep Inner/Left/Right/Semi/Anti HashJoin on equality,
// plus CROSS JOIN. Semi emits each left row once on match; Anti emits a left
// row when no match exists.
//
// Execution model: equality joins materialize only the build (hashed) side
// and stream the probe side chunk by chunk, emitting one output chunk per
// probe chunk (plus a trailing unmatched-build chunk for outer joins whose
// preserved side is the build). A spilled join recursively partitions both
// sides by join key until each partition fits under the memory limit (up to
// four rounds) and falls back to materialized probe. CROSS JOIN and
// non-equality ON still materialize both sides. Not implemented: full outer,
// merge/index join executors, parallel probe workers.
use crate::internal::exec::Executor;
use crate::join::hash_join_spill::{partition_count, partition_rows};
use sealdb_errno::{ERR_BAD_FIELD, Error, Result};
use sealdb_expression::{consume_query_mem, eval_expr_with_row, row_mem_size, rows_mem_size};
use sealdb_parser::ast::expressions::{BinaryOpExpr, ExprNode, ValueExpr};
use sealdb_parser::ast::{Join, JoinType};
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;
use sealdb_util::chunk::{Chunk, mem_row_limit};
use std::collections::HashMap;

/// Two-table hash join. Inner/outer probe on equality keys; Semi/Anti emit
/// left rows only; CROSS JOIN is a full cartesian product and never
/// spill-partitions (no join key).
pub struct HashJoinV1Exec {
    join: Join,
    left: Option<Box<dyn Executor>>,
    right: Option<Box<dyn Executor>>,
    schema: Vec<String>,
    /// Materialized output rows (CROSS/non-equality ON/spilled join paths).
    rows: Vec<Vec<Datum>>,
    /// Incremental equality-join probe state (build side in memory, probe
    /// side pulled from its child one chunk at a time).
    stream: Option<JoinStream>,
    mem_limit: usize,
    spilled: bool,
    emitted: bool,
    /// Qualified USING columns of the null-supplying side that the SELECT
    /// still references (`t2.a` above `t1 LEFT JOIN t2 USING(a)`). The join
    /// output carries them as hidden columns (`\u{1}`-prefixed names) so the
    /// parent filter/ordering sees the raw, non-coalesced value.
    hidden_using: Vec<String>,
    /// Coalesce USING/NATURAL columns into one output column. Disabled when the
    /// SELECT lists qualified stars (`t1.*, t2.*`), where TiDB returns every
    /// table's raw columns.
    coalesce_using: bool,
    /// Build-side preference (true = left side is hashed) derived from planner
    /// row estimates, matching TiDB's `chooseBuildSide` for cross joins.
    build_left: Option<bool>,
    /// Executor stands in for a `MergeJoin` plan, whose hash buckets prepend
    /// build rows even for cartesian joins.
    merge_join: bool,
    /// `NOT IN` anti join: three-valued null-aware semantics (structured
    /// `HashJoin.not_in` flag, ADR-0014 / AU-004).
    not_in: bool,
}

/// Equality-join probe state. The build side is hashed once in memory; the
/// probe child is consumed one chunk per `next()` call.
struct JoinStream {
    probe: Box<dyn Executor>,
    /// Qualified schema of the probe / build sides.
    probe_schema: Vec<String>,
    build_schema: Vec<String>,
    build_rows: Vec<Vec<Datum>>,
    index: HashMap<String, Vec<usize>>,
    /// Outer join whose preserved side is the build side: rows with a match.
    matched_build: Vec<bool>,
    left_width: usize,
    right_width: usize,
    /// Precomputed USING-coalesce output column projection over a raw pair
    /// row (`[left_raw…, right_raw…]`), including hidden raw columns.
    project_idx: Option<Vec<usize>>,
    kind: StreamKind,
    done: bool,
}

enum StreamKind {
    Inner {
        probe_key: ExprNode,
        build_key: ExprNode,
        residual: Vec<ExprNode>,
        pair_schema: Vec<String>,
    },
    Semi {
        probe_key: ExprNode,
        build_key: ExprNode,
        residual: Vec<ExprNode>,
        pair_schema: Vec<String>,
    },
    Anti {
        probe_key: ExprNode,
        build_key: ExprNode,
        residual: Vec<ExprNode>,
        pair_schema: Vec<String>,
    },
    /// Outer join whose preserved side is the probe side; each unmatched probe
    /// row is null-padded immediately.
    OuterProbe {
        probe_key: ExprNode,
        build_key: ExprNode,
        residual: Vec<ExprNode>,
        pair_schema: Vec<String>,
        outer_is_left: bool,
    },
    /// Outer join whose preserved side is the build side; matched rows come
    /// out as the probe streams, unmatched build rows are emitted last.
    OuterBuildPreserved {
        probe_key: ExprNode,
        build_key: ExprNode,
        residual: Vec<ExprNode>,
        pair_schema: Vec<String>,
        build_is_left: bool,
    },
    /// `NOT IN` anti join (three-valued semantics): probe rows whose pairs all
    /// evaluate to FALSE are kept.
    AntiNotIn {
        on: ExprNode,
        pair_schema: Vec<String>,
        left_schema: Vec<String>,
        right_schema: Vec<String>,
    },
}

impl HashJoinV1Exec {
    pub fn new(join: Join, left: Box<dyn Executor>, right: Box<dyn Executor>) -> Self {
        Self {
            join,
            left: Some(left),
            right: Some(right),
            schema: Vec::new(),
            rows: Vec::new(),
            stream: None,
            mem_limit: mem_row_limit(),
            spilled: false,
            emitted: false,
            hidden_using: Vec::new(),
            coalesce_using: true,
            build_left: None,
            merge_join: false,
            not_in: false,
        }
    }

    pub fn with_not_in(mut self, not_in: bool) -> Self {
        self.not_in = not_in;
        self
    }

    pub fn with_build_left(mut self, build_left: Option<bool>) -> Self {
        self.build_left = build_left;
        self
    }

    pub fn with_merge_join(mut self, merge_join: bool) -> Self {
        self.merge_join = merge_join;
        self
    }

    /// Keep every raw column of both sides (qualified `t1.*` star expansion).
    pub fn with_coalesce_using(mut self, coalesce: bool) -> Self {
        self.coalesce_using = coalesce;
        self
    }

    /// Expose raw (non-coalesced) USING columns from the dropped side.
    pub fn with_hidden_using(mut self, cols: Vec<String>) -> Self {
        self.hidden_using = cols;
        self
    }

    pub fn with_mem_limit(mut self, mem_limit: usize) -> Self {
        self.mem_limit = mem_limit;
        self
    }

    pub fn spilled(&self) -> bool {
        self.spilled
    }
}

impl HashJoinV1Exec {
    fn left_exec(&mut self) -> &mut dyn Executor {
        self.left
            .as_mut()
            .expect("hash join left executor")
            .as_mut()
    }

    fn right_exec(&mut self) -> &mut dyn Executor {
        self.right
            .as_mut()
            .expect("hash join right executor")
            .as_mut()
    }

    fn take_child(&mut self, left: bool) -> Box<dyn Executor> {
        if left {
            self.left.take().expect("hash join left executor")
        } else {
            self.right.take().expect("hash join right executor")
        }
    }

    fn collect_child(&mut self, left: bool) -> Result<Vec<Vec<Datum>>> {
        if left {
            collect_rows(self.left_exec())
        } else {
            collect_rows(self.right_exec())
        }
    }

    /// Switch the equi-join path to incremental probing: the build side is
    /// already materialized in `build_rows`, the probe child stays open and is
    /// consumed chunk by chunk from `next()`.
    #[allow(clippy::too_many_arguments)]
    fn open_stream(
        &mut self,
        probe_is_left: bool,
        build_rows: Vec<Vec<Datum>>,
        left_schema: &[String],
        right_schema: &[String],
        left_raw: &[String],
        right_raw: &[String],
        left_width: usize,
        right_width: usize,
        left_key: ExprNode,
        right_key: ExprNode,
        residual: Vec<ExprNode>,
        hidden_idx: &[usize],
        coalesce_right: bool,
    ) -> Result<()> {
        let build_is_left = !probe_is_left;
        let (build_schema, probe_schema) = if build_is_left {
            (left_schema.to_vec(), right_schema.to_vec())
        } else {
            (right_schema.to_vec(), left_schema.to_vec())
        };
        let (build_key, probe_key) = if build_is_left {
            (left_key, right_key)
        } else {
            (right_key, left_key)
        };
        let pair_schema: Vec<String> = if build_is_left {
            build_schema
                .iter()
                .chain(probe_schema.iter())
                .cloned()
                .collect()
        } else {
            probe_schema
                .iter()
                .chain(build_schema.iter())
                .cloned()
                .collect()
        };
        let index = build_index(&build_rows, &build_schema, &build_key)?;
        // Which outer joins match `probe_outer_build_preserved`: LEFT JOIN with
        // the preserved left side hashed, RIGHT JOIN with the preserved right
        // side hashed. The opposite choices hash the non-preserved side and use
        // `probe_outer`.
        let preserve_build = match self.join.tp {
            JoinType::LeftOuter => self.build_left == Some(true),
            JoinType::RightOuter => self.build_left == Some(false),
            _ => false,
        };
        let kind = match self.join.tp {
            JoinType::Inner => StreamKind::Inner {
                probe_key,
                build_key,
                residual,
                pair_schema,
            },
            JoinType::Semi => StreamKind::Semi {
                probe_key,
                build_key,
                residual,
                pair_schema,
            },
            JoinType::Anti => StreamKind::Anti {
                probe_key,
                build_key,
                residual,
                pair_schema,
            },
            JoinType::LeftOuter | JoinType::RightOuter if preserve_build => {
                StreamKind::OuterBuildPreserved {
                    probe_key,
                    build_key,
                    residual,
                    pair_schema,
                    build_is_left,
                }
            }
            JoinType::LeftOuter | JoinType::RightOuter => StreamKind::OuterProbe {
                probe_key,
                build_key,
                residual,
                pair_schema,
                outer_is_left: probe_is_left,
            },
            JoinType::Cross => unreachable!("cross join is materialized"),
        };
        let matched_build = match kind {
            StreamKind::OuterBuildPreserved { .. } => vec![false; build_rows.len()],
            _ => Vec::new(),
        };
        // TiDB tracks the hash-join build side (the materialized table),
        // not the streaming probe output.
        consume_query_mem(rows_mem_size(&build_rows))?;
        let probe = self.take_child(probe_is_left);
        let project_idx = using_project_indices(
            left_width,
            left_raw,
            right_raw,
            &self.join.using_cols,
            hidden_idx,
            coalesce_right,
            self.coalesce_using,
        );
        self.stream = Some(JoinStream {
            probe,
            probe_schema,
            build_schema,
            build_rows,
            index,
            matched_build,
            left_width,
            right_width,
            project_idx,
            kind,
            done: false,
        });
        Ok(())
    }

    /// Spill fallback: partition both sides by join key and join partition by
    /// partition, recursively re-partitioning any partition that still exceeds
    /// `mem_limit` (up to [`MAX_HASH_JOIN_SPILL_ROUNDS`] rounds), then coalesce
    /// USING columns.
    #[allow(clippy::too_many_arguments)]
    fn spilled_join(
        &mut self,
        left_rows: &[Vec<Datum>],
        right_rows: &[Vec<Datum>],
        left_schema: &[String],
        right_schema: &[String],
        left_raw: &[String],
        right_raw: &[String],
        left_key: &ExprNode,
        right_key: &ExprNode,
        residual: &[&ExprNode],
        hidden_idx: &[usize],
        left_width: usize,
        right_width: usize,
        coalesce_right: bool,
        build_left: bool,
    ) -> Result<()> {
        self.rows = join_spilled_partition(
            self.join.tp,
            left_rows.to_vec(),
            right_rows.to_vec(),
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            build_left,
            self.mem_limit,
            MAX_HASH_JOIN_SPILL_ROUNDS,
        )?;
        if self.coalesce_using && !self.join.using_cols.is_empty() {
            self.rows = if coalesce_right {
                project_using_rows_right(
                    std::mem::take(&mut self.rows),
                    left_raw,
                    right_raw,
                    &self.join.using_cols,
                    hidden_idx,
                )
            } else {
                project_using_rows(
                    std::mem::take(&mut self.rows),
                    left_width,
                    right_raw,
                    &self.join.using_cols,
                    hidden_idx,
                )
            };
        }
        Ok(())
    }
}

/// Maximum recursive partition rounds for a spilled hash join (mirrors the
/// aggregate spill recursion bound).
const MAX_HASH_JOIN_SPILL_ROUNDS: usize = 4;

type SpillPair = (Vec<Vec<Datum>>, Vec<Vec<Datum>>);

/// Join one spilled partition pair, recursively partitioning oversized inputs
/// until both sides fit under `mem_limit` or the round budget is exhausted. A
/// partition that all keys hash into stays whole (no progress) and falls back
/// directly to the in-memory probe join.
#[allow(clippy::too_many_arguments)]
fn join_spilled_partition(
    tp: JoinType,
    left_rows: Vec<Vec<Datum>>,
    right_rows: Vec<Vec<Datum>>,
    left_schema: &[String],
    right_schema: &[String],
    left_key: &ExprNode,
    right_key: &ExprNode,
    residual: &[&ExprNode],
    left_width: usize,
    right_width: usize,
    build_left: bool,
    mem_limit: usize,
    rounds_left: usize,
) -> Result<Vec<Vec<Datum>>> {
    let oversized = left_rows.len() >= mem_limit || right_rows.len() >= mem_limit;
    if !oversized || rounds_left == 0 || left_rows.is_empty() || right_rows.is_empty() {
        return probe_join(
            tp,
            &left_rows,
            &right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            build_left,
        );
    }
    let mut left_parts = partition_rows(left_rows, left_schema, left_key, partition_count())?;
    let mut right_parts = partition_rows(right_rows, right_schema, right_key, partition_count())?;
    let mut pairs: Vec<SpillPair> = Vec::with_capacity(partition_count());
    for (left_part, right_part) in left_parts.iter_mut().zip(right_parts.iter_mut()) {
        pairs.push((left_part.read_all()?, right_part.read_all()?));
    }
    let nonempty = pairs
        .iter()
        .filter(|(left, right)| !left.is_empty() || !right.is_empty())
        .count();
    if nonempty <= 1 {
        // No partition split: all rows hash to one bucket, so further rounds
        // cannot reduce the working set.
        let (left, right) = pairs
            .into_iter()
            .find(|(left, right)| !left.is_empty() || !right.is_empty())
            .unwrap_or_default();
        return probe_join(
            tp,
            &left,
            &right,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            build_left,
        );
    }
    let mut out = Vec::new();
    for (left, right) in pairs {
        if left.is_empty() && right.is_empty() {
            continue;
        }
        if left.is_empty() || right.is_empty() {
            // No key can match across an empty side; outer joins still need to
            // null-pad the preserved side.
            out.extend(probe_join(
                tp,
                &left,
                &right,
                left_schema,
                right_schema,
                left_key,
                right_key,
                residual,
                left_width,
                right_width,
                build_left,
            )?);
            continue;
        }
        out.extend(join_spilled_partition(
            tp,
            left,
            right,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            build_left,
            mem_limit,
            rounds_left - 1,
        )?);
    }
    Ok(out)
}

impl Executor for HashJoinV1Exec {
    fn open(&mut self) -> Result<()> {
        self.rows.clear();
        self.stream = None;
        self.spilled = false;
        self.emitted = false;
        self.left_exec().open()?;
        self.right_exec().open()?;
        let left_raw = self.left_exec().schema().to_vec();
        let right_raw = self.right_exec().schema().to_vec();
        // Qualified copies are only for join-key / ON expression eval.
        let left_schema = qualify_schema(&left_raw, &self.join.left.name);
        let right_schema = qualify_schema(&right_raw, &self.join.right.name);
        let left_width = left_schema.len();
        let right_width = right_schema.len();
        validate_using_cols(&self.join.using_cols, &left_raw, &right_raw)?;
        // Semi/Anti keep the probe (left) schema so SELECT * FROM t1 WHERE EXISTS
        // still returns t1 columns rather than a concatenated join row.
        // Always keep `alias.col` on inner/cross joins so nested joins and
        // ORDER BY `cte_as_3.col_19` retain table identity (qualifying the whole
        // left with join.left.name would mis-label earlier tables). Display
        // strips to bare names in ExecutorBuilder::run (TiDB SELECT * headers).
        // USING coalesces shared names: emit left once, drop matching right cols.
        self.schema = if self.join.tp.is_semi_anti() {
            left_raw.clone()
        } else if self.join.using_cols.is_empty() || !self.coalesce_using {
            left_schema
                .iter()
                .cloned()
                .chain(right_schema.iter().cloned())
                .collect()
        } else if matches!(self.join.tp, JoinType::RightOuter) {
            coalesce_using_schema_right(&left_schema, &right_schema, &self.join.using_cols)
        } else {
            coalesce_using_schema(&left_schema, &right_schema, &self.join.using_cols)
        };
        let coalesce_right = matches!(self.join.tp, JoinType::RightOuter);
        // Hidden raw USING columns from the null-supplying side (`t2.a` above
        // `t1 LEFT JOIN t2 USING(a)`): parent filters need the pre-coalesced
        // value, but bare-name resolution and result headers must not see them.
        let mut hidden_idx: Vec<usize> = Vec::new();
        if self.coalesce_using && !self.join.using_cols.is_empty() {
            for qual in &self.hidden_using {
                let Some((_, bare)) = qual.rsplit_once('.') else {
                    continue;
                };
                let (raw, base) = if coalesce_right {
                    (&left_raw, 0usize)
                } else {
                    (&right_raw, left_width)
                };
                if let Some(i) = raw.iter().position(|c| {
                    c.rsplit_once('.')
                        .map(|(_, n)| n)
                        .unwrap_or(c)
                        .eq_ignore_ascii_case(bare)
                }) {
                    hidden_idx.push(base + i);
                    self.schema.push(format!("\u{1}{qual}"));
                }
            }
        }
        // `NOT IN` anti join: three-valued semantics — a NULL on either side
        // never proves the row absent (unlike NOT EXISTS anti joins). The right
        // side is hashed and the left probe streams.
        if self.join.tp == JoinType::Anti && self.not_in {
            let on = self.join.on.clone();
            let right_rows = self.collect_child(false)?;
            let mut pair_schema = left_schema.clone();
            pair_schema.extend(right_schema.iter().cloned());
            let project_idx = using_project_indices(
                left_width,
                &left_raw,
                &right_raw,
                &self.join.using_cols,
                &hidden_idx,
                coalesce_right,
                self.coalesce_using,
            );
            let probe = self.take_child(true);
            self.stream = Some(JoinStream {
                probe,
                probe_schema: left_schema.clone(),
                build_schema: right_schema.clone(),
                build_rows: right_rows,
                index: HashMap::new(),
                matched_build: Vec::new(),
                left_width,
                right_width,
                project_idx,
                kind: StreamKind::AntiNotIn {
                    on,
                    pair_schema,
                    left_schema: left_schema.clone(),
                    right_schema: right_schema.clone(),
                },
                done: false,
            });
            return Ok(());
        }
        // CROSS JOIN / non-equality ON (e.g. `ON (sub.col)` truthiness) →
        // cartesian product then filter; no hash keys, both sides materialized.
        if self.join.tp == JoinType::Cross
            || !join_on_is_equijoin(&self.join.on, &left_schema, &right_schema)
        {
            let left_rows = self.collect_child(true)?;
            let right_rows = self.collect_child(false)?;
            let full_schema: Vec<String> = left_schema
                .iter()
                .cloned()
                .chain(right_schema.iter().cloned())
                .collect();
            // Semi/Anti keep only the probe columns: fold the cartesian product
            // back to the left row instead of emitting joined rows.
            if self.join.tp.is_semi_anti() {
                self.rows = probe_semi_anti_non_equi(
                    self.join.tp,
                    &left_rows,
                    &right_rows,
                    &full_schema,
                    &self.join.on,
                    left_width,
                )?;
                return Ok(());
            }
            if matches!(self.join.tp, JoinType::LeftOuter | JoinType::RightOuter) {
                // No equality keys: evaluate ON per candidate pair, then
                // null-extend the preserved side when nothing matched.
                // Also covers `ON TRUE` with an empty Dual build (planner
                // rewrites `ON 1=0` → Dual null-supplying + trivial ON): a
                // plain cross product would drop every preserved row.
                self.rows = probe_outer_non_equi(
                    self.join.tp,
                    &left_rows,
                    &right_rows,
                    &full_schema,
                    &self.join.on,
                    left_width,
                    right_width,
                )?;
            } else {
                self.rows = probe_cross_tracked(
                    &left_rows,
                    &right_rows,
                    self.join.tp,
                    self.build_left,
                    self.merge_join,
                )?;
                if !is_trivial_on_true(&self.join.on) {
                    self.rows = filter_rows_by_on(
                        std::mem::take(&mut self.rows),
                        &full_schema,
                        &self.join.on,
                    )?;
                }
            }
            if self.coalesce_using && !self.join.using_cols.is_empty() {
                self.rows = if coalesce_right {
                    project_using_rows_right(
                        std::mem::take(&mut self.rows),
                        &left_raw,
                        &right_raw,
                        &self.join.using_cols,
                        &hidden_idx,
                    )
                } else {
                    project_using_rows(
                        std::mem::take(&mut self.rows),
                        left_width,
                        &right_raw,
                        &self.join.using_cols,
                        &hidden_idx,
                    )
                };
            }
            return Ok(());
        }
        // The hash keys are the cross-side equality; every other conjunct
        // (`a.pk > b.pk`, single-side `t.a != 3`, ...) is a residual that must
        // hold for each candidate pair — otherwise an outer join would report
        // key-only matches.
        let (left_key, right_key, residual_refs) = split_on_conditions(
            &self.join.on,
            &self.join.left.name,
            &self.join.right.name,
            &left_schema,
            &right_schema,
            self.join.tp,
        )?;
        let residual: Vec<ExprNode> = residual_refs.into_iter().cloned().collect();
        // Probe/build roles under the same ordering rules as `probe_join`:
        // inner/semi/anti always probe the left side and hash the right;
        // outer joins depend on the build-side choice (a `None` choice needs
        // both row counts to match TiDB's smaller-side build, so it falls back
        // to the materializing path).
        let probe_is_left = match self.join.tp {
            JoinType::Inner | JoinType::Semi | JoinType::Anti => Some(true),
            JoinType::LeftOuter | JoinType::RightOuter => match self.build_left {
                Some(true) => Some(false),
                Some(false) => Some(true),
                None => None,
            },
            JoinType::Cross => None,
        };
        if let Some(probe_is_left) = probe_is_left {
            let build_is_left = !probe_is_left;
            let build_rows = self.collect_child(build_is_left)?;
            if build_rows.len() < self.mem_limit {
                self.open_stream(
                    probe_is_left,
                    build_rows,
                    &left_schema,
                    &right_schema,
                    &left_raw,
                    &right_raw,
                    left_width,
                    right_width,
                    left_key,
                    right_key,
                    residual,
                    &hidden_idx,
                    coalesce_right,
                )?;
                return Ok(());
            }
            // Build side exceeds the spill threshold: materialize the probe
            // side and partition both sides (single-round spill fallback).
            let probe_rows = self.collect_child(probe_is_left)?;
            let (left_rows, right_rows) = if probe_is_left {
                (probe_rows, build_rows)
            } else {
                (build_rows, probe_rows)
            };
            let residual_refs: Vec<&ExprNode> = residual.iter().collect();
            self.spilled = true;
            let build_left = self
                .build_left
                .unwrap_or(left_rows.len() < right_rows.len());
            self.spilled_join(
                &left_rows,
                &right_rows,
                &left_schema,
                &right_schema,
                &left_raw,
                &right_raw,
                &left_key,
                &right_key,
                &residual_refs,
                &hidden_idx,
                left_width,
                right_width,
                coalesce_right,
                build_left,
            )?;
            return Ok(());
        }
        // Outer join without an explicit build-side choice: row order depends
        // on which side is smaller, so both sides are materialized as before.
        let left_rows = self.collect_child(true)?;
        let right_rows = self.collect_child(false)?;
        let build_left = self
            .build_left
            .unwrap_or(left_rows.len() < right_rows.len());
        let residual_refs: Vec<&ExprNode> = residual.iter().collect();
        if left_rows.len() < self.mem_limit && right_rows.len() < self.mem_limit {
            self.rows = probe_join(
                self.join.tp,
                &left_rows,
                &right_rows,
                &left_schema,
                &right_schema,
                &left_key,
                &right_key,
                &residual_refs,
                left_width,
                right_width,
                build_left,
            )?;
            if self.coalesce_using && !self.join.using_cols.is_empty() {
                self.rows = if coalesce_right {
                    project_using_rows_right(
                        std::mem::take(&mut self.rows),
                        &left_raw,
                        &right_raw,
                        &self.join.using_cols,
                        &hidden_idx,
                    )
                } else {
                    project_using_rows(
                        std::mem::take(&mut self.rows),
                        left_width,
                        &right_raw,
                        &self.join.using_cols,
                        &hidden_idx,
                    )
                };
            }
            // TiDB tracks the hash-join build side (the materialized table),
            // not the streaming probe output.
            consume_query_mem(rows_mem_size(&right_rows))?;
            return Ok(());
        }
        self.spilled = true;
        self.spilled_join(
            &left_rows,
            &right_rows,
            &left_schema,
            &right_schema,
            &left_raw,
            &right_raw,
            &left_key,
            &right_key,
            &residual_refs,
            &hidden_idx,
            left_width,
            right_width,
            coalesce_right,
            build_left,
        )?;
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if let Some(stream) = self.stream.as_mut() {
            return stream.next_chunk(self.schema.len());
        }
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        let rows = std::mem::take(&mut self.rows);
        Ok(Some(chunk_from_rows(self.schema.len(), rows)))
    }

    fn close(&mut self) -> Result<()> {
        if let Some(mut stream) = self.stream.take() {
            stream.probe.close()?;
        }
        if let Some(mut exec) = self.left.take() {
            exec.close()?;
        }
        if let Some(mut exec) = self.right.take() {
            exec.close()?;
        }
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

impl JoinStream {
    fn next_chunk(&mut self, schema_len: usize) -> Result<Option<Chunk>> {
        if self.done {
            return Ok(None);
        }
        loop {
            let Some(input) = self.probe.next()? else {
                self.done = true;
                return match self.take_tail()? {
                    Some(rows) if !rows.is_empty() => Ok(Some(chunk_from_rows(schema_len, rows))),
                    _ => Ok(None),
                };
            };
            let mut out = Vec::new();
            for i in 0..input.num_rows() {
                let row = input.get_row(i);
                self.probe_row(&row, &mut out)?;
            }
            if !out.is_empty() {
                return Ok(Some(chunk_from_rows(schema_len, out)));
            }
        }
    }

    fn probe_row(&mut self, probe: &[Datum], out: &mut Vec<Vec<Datum>>) -> Result<()> {
        let JoinStream {
            probe_schema,
            build_schema,
            build_rows,
            index,
            matched_build,
            left_width,
            right_width,
            project_idx,
            kind,
            ..
        } = self;
        match kind {
            StreamKind::Inner {
                probe_key,
                build_key,
                residual,
                pair_schema,
            } => {
                let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
                if key.is_null() {
                    return Ok(());
                }
                for bi in matched_ids(index, &key, build_rows, build_schema, build_key)? {
                    let build = &build_rows[bi];
                    if residual_passes_owned(residual, pair_schema, probe, build)? {
                        emit_row(out, project_idx, concat_row(probe, build));
                    }
                }
            }
            StreamKind::Semi {
                probe_key,
                build_key,
                residual,
                pair_schema,
            } => {
                let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
                if key.is_null() {
                    return Ok(());
                }
                let mut matched = false;
                for bi in matched_ids(index, &key, build_rows, build_schema, build_key)? {
                    let build = &build_rows[bi];
                    if residual_passes_owned(residual, pair_schema, probe, build)? {
                        matched = true;
                        break;
                    }
                }
                if matched {
                    emit_row(out, project_idx, probe.to_vec());
                }
            }
            StreamKind::Anti {
                probe_key,
                build_key,
                residual,
                pair_schema,
            } => {
                let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
                let mut matched = false;
                if !key.is_null() {
                    for bi in matched_ids(index, &key, build_rows, build_schema, build_key)? {
                        let build = &build_rows[bi];
                        if residual_passes_owned(residual, pair_schema, probe, build)? {
                            matched = true;
                            break;
                        }
                    }
                }
                if !matched {
                    emit_row(out, project_idx, probe.to_vec());
                }
            }
            StreamKind::OuterProbe {
                probe_key,
                build_key,
                residual,
                pair_schema,
                outer_is_left,
            } => {
                let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
                let mut matched = false;
                if !key.is_null() {
                    for bi in matched_ids(index, &key, build_rows, build_schema, build_key)? {
                        let build = &build_rows[bi];
                        let (left, right): (&[Datum], &[Datum]) = if *outer_is_left {
                            (probe, build.as_slice())
                        } else {
                            (build.as_slice(), probe)
                        };
                        if !residual_passes_owned(residual, pair_schema, left, right)? {
                            continue;
                        }
                        matched = true;
                        emit_row(out, project_idx, concat_row(left, right));
                    }
                }
                if !matched {
                    let row = if *outer_is_left {
                        concat_row(probe, &vec![Datum::Null; *right_width])
                    } else {
                        concat_row(&vec![Datum::Null; *left_width], probe)
                    };
                    emit_row(out, project_idx, row);
                }
            }
            StreamKind::OuterBuildPreserved {
                probe_key,
                build_key,
                residual,
                pair_schema,
                build_is_left,
            } => {
                let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
                if key.is_null() {
                    return Ok(());
                }
                for bi in matched_ids(index, &key, build_rows, build_schema, build_key)? {
                    let build = &build_rows[bi];
                    let (left, right): (&[Datum], &[Datum]) = if *build_is_left {
                        (build.as_slice(), probe)
                    } else {
                        (probe, build.as_slice())
                    };
                    if !residual_passes_owned(residual, pair_schema, left, right)? {
                        continue;
                    }
                    if let Some(flag) = matched_build.get_mut(bi) {
                        *flag = true;
                    }
                    emit_row(out, project_idx, concat_row(left, right));
                }
            }
            StreamKind::AntiNotIn {
                on,
                pair_schema,
                left_schema,
                right_schema,
            } => {
                let mut keep = true;
                for right in build_rows.iter() {
                    let mut pair = probe.to_vec();
                    pair.extend(right.iter().cloned());
                    let v = eval_not_in_pair(
                        on,
                        left_schema,
                        right_schema,
                        probe,
                        right,
                        pair_schema,
                        &pair,
                    )?;
                    let trueish = match &v {
                        Datum::Null => true,
                        Datum::I64(n) => *n != 0,
                        Datum::U64(n) => *n != 0,
                        Datum::F64(f) => *f != 0.0,
                        Datum::Bool(b) => *b,
                        Datum::Bytes(b) => !b.is_empty(),
                        _ => false,
                    };
                    if trueish {
                        keep = false;
                        break;
                    }
                }
                if keep {
                    emit_row(out, project_idx, probe.to_vec());
                }
            }
        }
        Ok(())
    }

    fn take_tail(&mut self) -> Result<Option<Vec<Vec<Datum>>>> {
        let JoinStream {
            build_rows,
            matched_build,
            left_width,
            right_width,
            project_idx,
            kind,
            ..
        } = self;
        let StreamKind::OuterBuildPreserved { build_is_left, .. } = kind else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for (bi, build) in build_rows.iter().enumerate() {
            if matched_build.get(bi).copied().unwrap_or(false) {
                continue;
            }
            let row = if *build_is_left {
                concat_row(build, &vec![Datum::Null; *right_width])
            } else {
                concat_row(&vec![Datum::Null; *left_width], build)
            };
            emit_row(&mut out, project_idx, row);
        }
        Ok(Some(out))
    }
}

fn chunk_from_rows(schema_len: usize, rows: Vec<Vec<Datum>>) -> Chunk {
    let mut chunk = Chunk::new(schema_len, rows.len());
    for row in rows {
        chunk.append_row(row);
    }
    chunk
}

/// Apply the precomputed USING-coalesce projection to a raw pair row.
fn emit_row(out: &mut Vec<Vec<Datum>>, project_idx: &Option<Vec<usize>>, row: Vec<Datum>) {
    match project_idx {
        Some(idx) => out.push(
            idx.iter()
                .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null))
                .collect(),
        ),
        None => out.push(row),
    }
}

/// Column projection of a raw `[left_raw…, right_raw…]` pair row for a
/// coalesced USING join, followed by any hidden raw columns.
#[allow(clippy::too_many_arguments)]
fn using_project_indices(
    left_width: usize,
    left_raw: &[String],
    right_raw: &[String],
    using_cols: &[String],
    hidden_idx: &[usize],
    coalesce_right: bool,
    coalesce_using: bool,
) -> Option<Vec<usize>> {
    if !coalesce_using || using_cols.is_empty() {
        return None;
    }
    let mut idx = Vec::new();
    if coalesce_right {
        let drop_left: std::collections::HashSet<String> =
            using_cols.iter().map(|c| c.to_ascii_lowercase()).collect();
        idx.extend((0..right_raw.len()).map(|i| left_width + i));
        for (i, col) in left_raw.iter().enumerate() {
            if !drop_left.contains(&bare_col(col).to_ascii_lowercase()) {
                idx.push(i);
            }
        }
    } else {
        let drop_right: std::collections::HashSet<String> =
            using_cols.iter().map(|c| c.to_ascii_lowercase()).collect();
        idx.extend(0..left_width);
        for (i, col) in right_raw.iter().enumerate() {
            if !drop_right.contains(&bare_col(col).to_ascii_lowercase()) {
                idx.push(left_width + i);
            }
        }
    }
    idx.extend(hidden_idx.iter().copied());
    Some(idx)
}

#[allow(clippy::too_many_arguments)]
fn probe_join(
    tp: JoinType,
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    left_schema: &[String],
    right_schema: &[String],
    left_key: &ExprNode,
    right_key: &ExprNode,
    residual: &[&ExprNode],
    left_width: usize,
    right_width: usize,
    build_left: bool,
) -> Result<Vec<Vec<Datum>>> {
    match tp {
        JoinType::Inner => probe_inner(
            left_rows,
            right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
        ),
        // TiDB streams the non-preserved side when the preserved side builds;
        // when the preserved side is built, matched rows come out in probe
        // (non-preserved) order and unmatched build rows last.
        JoinType::LeftOuter if build_left => probe_outer_build_preserved(
            right_rows,
            left_rows,
            right_schema,
            left_schema,
            right_key,
            left_key,
            residual,
            left_width,
            right_width,
            true,
        ),
        JoinType::LeftOuter => probe_outer(
            left_rows,
            right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            true,
        ),
        // Probe is the preserved right side; output rows stay `[left, right]`,
        // so an unmatched row null-pads the *build* (original left) width.
        JoinType::RightOuter if !build_left => probe_outer_build_preserved(
            left_rows,
            right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
            left_width,
            right_width,
            false,
        ),
        JoinType::RightOuter => probe_outer(
            right_rows,
            left_rows,
            right_schema,
            left_schema,
            right_key,
            left_key,
            residual,
            left_width,
            right_width,
            false,
        ),
        JoinType::Cross => Ok(probe_cross(left_rows, right_rows)),
        JoinType::Semi => probe_semi(
            left_rows,
            right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
        ),
        JoinType::Anti => probe_anti(
            left_rows,
            right_rows,
            left_schema,
            right_schema,
            left_key,
            right_key,
            residual,
        ),
    }
}

/// Emit each left row once when any right row shares the join key (EXISTS / IN).
fn probe_semi(
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    left_schema: &[String],
    right_schema: &[String],
    left_key: &ExprNode,
    right_key: &ExprNode,
    residual: &[&ExprNode],
) -> Result<Vec<Vec<Datum>>> {
    let index = build_index(right_rows, right_schema, right_key)?;
    let mut pair_schema = left_schema.to_vec();
    pair_schema.extend(right_schema.iter().cloned());
    let mut out = Vec::new();
    for left in left_rows {
        let key = eval_expr_with_row(left_key, left_schema, left)?;
        if key.is_null() {
            continue;
        }
        let matched = {
            let mut any = false;
            for ri in matched_ids(&index, &key, right_rows, right_schema, right_key)? {
                let right = &right_rows[ri];
                if residual_passes(residual, &pair_schema, left, right)? {
                    any = true;
                    break;
                }
            }
            any
        };
        if matched {
            out.push(left.clone());
        }
    }
    Ok(out)
}

/// Evaluate the `NOT IN` ON condition for one candidate pair. Outer and inner
/// queries often reuse the same table alias (`t`), so both sides of the
/// rewritten equality carry the same qualifier and the concatenated pair
/// schema duplicates `t.a`; bind each side against its own schema instead.
fn eval_not_in_pair(
    expr: &ExprNode,
    left_schema: &[String],
    right_schema: &[String],
    left: &[Datum],
    right: &[Datum],
    pair_schema: &[String],
    pair_row: &[Datum],
) -> Result<Datum> {
    match expr {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            let lv = eval_not_in_pair(
                &bin.left,
                left_schema,
                right_schema,
                left,
                right,
                pair_schema,
                pair_row,
            )?;
            let rv = eval_not_in_pair(
                &bin.right,
                left_schema,
                right_schema,
                left,
                right,
                pair_schema,
                pair_row,
            )?;
            let truth = |v: &Datum| -> Option<bool> {
                match v {
                    Datum::Null => None,
                    Datum::I64(n) => Some(*n != 0),
                    Datum::U64(n) => Some(*n != 0),
                    Datum::F64(f) => Some(*f != 0.0),
                    Datum::Bool(b) => Some(*b),
                    Datum::Bytes(b) => Some(!b.is_empty()),
                    _ => Some(false),
                }
            };
            Ok(match (truth(&lv), truth(&rv)) {
                (Some(false), _) | (_, Some(false)) => Datum::I64(0),
                (Some(true), Some(true)) => Datum::I64(1),
                _ => Datum::Null,
            })
        }
        ExprNode::Binary(bin) if matches!(bin.op, Op::Eq | Op::NullSafeEq) => {
            let eval_left = eval_expr_with_row(&bin.left, left_schema, left);
            let eval_right = eval_expr_with_row(&bin.right, right_schema, right);
            let (lv, rv) = match (eval_left, eval_right) {
                (Ok(lv), Ok(rv)) => (lv, rv),
                _ => {
                    let lv = eval_expr_with_row(&bin.left, right_schema, right)?;
                    let rv = eval_expr_with_row(&bin.right, left_schema, left)?;
                    (rv, lv)
                }
            };
            if lv.is_null() || rv.is_null() {
                return Ok(Datum::Null);
            }
            let eq_expr = ExprNode::Binary(BinaryOpExpr {
                op: Op::Eq,
                left: Box::new(ExprNode::Value(ValueExpr { datum: lv })),
                right: Box::new(ExprNode::Value(ValueExpr { datum: rv })),
                single_cnf_item: false,
            });
            eval_expr_with_row(&eq_expr, pair_schema, pair_row)
        }
        other => eval_expr_with_row(other, pair_schema, pair_row),
    }
}

/// Emit a left row when no right row shares the join key (NOT EXISTS).
fn probe_anti(
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    left_schema: &[String],
    right_schema: &[String],
    left_key: &ExprNode,
    right_key: &ExprNode,
    residual: &[&ExprNode],
) -> Result<Vec<Vec<Datum>>> {
    let index = build_index(right_rows, right_schema, right_key)?;
    let mut pair_schema = left_schema.to_vec();
    pair_schema.extend(right_schema.iter().cloned());
    let mut out = Vec::new();
    for left in left_rows {
        let key = eval_expr_with_row(left_key, left_schema, left)?;
        let mut matched = false;
        if !key.is_null() {
            for ri in matched_ids(&index, &key, right_rows, right_schema, right_key)? {
                let right = &right_rows[ri];
                if residual_passes(residual, &pair_schema, left, right)? {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            out.push(left.clone());
        }
    }
    Ok(out)
}

/// Concatenate every left row with every right row (CROSS JOIN / comma join).
///
/// TiDB scans the smaller join side into the hash table (build) and lets the
/// other side (probe) drive the output loop; bucket chains are prepended, so
/// matched build rows come back in reverse insertion order. With equal sizes
/// the inner/right side is the build side.
/// Cartesian product charged against `tidb_mem_quota_query` row by row, so a
/// runaway cross join (TiDB integrationtest `TestCartesianJoinPanic`) aborts
/// with error 8175 instead of exhausting memory.
fn probe_cross_tracked(
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    tp: JoinType,
    preferred_build_left: Option<bool>,
    merge_join: bool,
) -> Result<Vec<Vec<Datum>>> {
    let mut out = Vec::with_capacity(left_rows.len().saturating_mul(right_rows.len()));
    let build_is_left = preferred_build_left.unwrap_or({
        if merge_join {
            left_rows.len() <= right_rows.len()
        } else {
            left_rows.len() < right_rows.len()
        }
    });
    let mut push = |row: Vec<Datum>| -> Result<()> {
        consume_query_mem(row_mem_size(&row))?;
        out.push(row);
        Ok(())
    };
    // Hash bucket chains prepend, so matched build rows come back in reverse
    // insertion order. Cross joins expose that build order; inner cartesian
    // joins (e.g. a constant-true ON) probe each side in scan order.
    let reverse = tp == JoinType::Cross || merge_join;
    let inner_loop = |rows: &[Vec<Datum>], rev: bool| -> Vec<Vec<Datum>> {
        if rev {
            rows.iter().rev().cloned().collect()
        } else {
            rows.to_vec()
        }
    };
    if build_is_left {
        for right in right_rows {
            for left in inner_loop(left_rows, reverse) {
                push(concat_row(&left, right))?;
            }
        }
    } else {
        for left in left_rows {
            for right in inner_loop(right_rows, reverse) {
                push(concat_row(left, &right))?;
            }
        }
    }
    Ok(out)
}

fn probe_cross(left_rows: &[Vec<Datum>], right_rows: &[Vec<Datum>]) -> Vec<Vec<Datum>> {
    let mut out = Vec::with_capacity(left_rows.len().saturating_mul(right_rows.len()));
    let build_is_left = left_rows.len() < right_rows.len();
    if build_is_left {
        for right in right_rows {
            for left in left_rows.iter().rev() {
                out.push(concat_row(left, right));
            }
        }
    } else {
        for left in left_rows {
            for right in right_rows.iter().rev() {
                out.push(concat_row(left, right));
            }
        }
    }
    out
}

fn collect_rows(exec: &mut dyn Executor) -> Result<Vec<Vec<Datum>>> {
    let mut rows = Vec::new();
    while let Some(chunk) = exec.next()? {
        for i in 0..chunk.num_rows() {
            rows.push(chunk.get_row(i));
        }
    }
    Ok(rows)
}

fn qualify_schema(schema: &[String], table: &str) -> Vec<String> {
    schema
        .iter()
        .map(|col| {
            if col.contains('.') {
                col.clone()
            } else {
                format!("{table}.{col}")
            }
        })
        .collect()
}

fn bare_col(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn validate_using_cols(using: &[String], left: &[String], right: &[String]) -> Result<()> {
    for col in using {
        let in_left = left.iter().any(|c| bare_col(c).eq_ignore_ascii_case(col));
        let in_right = right.iter().any(|c| bare_col(c).eq_ignore_ascii_case(col));
        if !in_left || !in_right {
            return Err(Error::new(
                ERR_BAD_FIELD,
                format!("Unknown column '{col}' in 'from clause'"),
            ));
        }
    }
    Ok(())
}

fn coalesce_using_schema(left: &[String], right: &[String], using: &[String]) -> Vec<String> {
    let drop_right: std::collections::HashSet<String> =
        using.iter().map(|c| c.to_ascii_lowercase()).collect();
    left.iter()
        .cloned()
        .chain(
            right
                .iter()
                .filter(|c| !drop_right.contains(&bare_col(c).to_ascii_lowercase()))
                .cloned(),
        )
        .collect()
}

/// RIGHT JOIN counterpart: the preserved (right) side owns the USING columns,
/// so its columns come first and the left duplicates are dropped
/// (`t1(a,c) RIGHT JOIN t2(a,d) USING(a)` → `t2.a, t2.d, t1.c`).
fn coalesce_using_schema_right(left: &[String], right: &[String], using: &[String]) -> Vec<String> {
    let drop_left: std::collections::HashSet<String> =
        using.iter().map(|c| c.to_ascii_lowercase()).collect();
    right
        .iter()
        .cloned()
        .chain(
            left.iter()
                .filter(|c| !drop_left.contains(&bare_col(c).to_ascii_lowercase()))
                .cloned(),
        )
        .collect()
}

fn project_using_rows(
    rows: Vec<Vec<Datum>>,
    left_width: usize,
    right: &[String],
    using: &[String],
    hidden: &[usize],
) -> Vec<Vec<Datum>> {
    let drop_right: std::collections::HashSet<String> =
        using.iter().map(|c| c.to_ascii_lowercase()).collect();
    let keep: Vec<usize> = (0..left_width)
        .chain((0..right.len()).filter_map(|i| {
            if drop_right.contains(&bare_col(&right[i]).to_ascii_lowercase()) {
                None
            } else {
                Some(left_width + i)
            }
        }))
        .collect();
    rows.into_iter()
        .map(|row| {
            let mut out: Vec<Datum> = keep
                .iter()
                .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null))
                .collect();
            out.extend(
                hidden
                    .iter()
                    .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null)),
            );
            out
        })
        .collect()
}

/// Rows for a RIGHT JOIN over USING columns: preserved side first.
fn project_using_rows_right(
    rows: Vec<Vec<Datum>>,
    left: &[String],
    right: &[String],
    using: &[String],
    hidden: &[usize],
) -> Vec<Vec<Datum>> {
    let drop_left: std::collections::HashSet<String> =
        using.iter().map(|c| c.to_ascii_lowercase()).collect();
    let keep: Vec<usize> = (0..right.len())
        .map(|i| left.len() + i)
        .chain(
            (0..left.len())
                .filter(|&i| !drop_left.contains(&bare_col(&left[i]).to_ascii_lowercase())),
        )
        .collect();
    rows.into_iter()
        .map(|row| {
            let mut out: Vec<Datum> = keep
                .iter()
                .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null))
                .collect();
            out.extend(
                hidden
                    .iter()
                    .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null)),
            );
            out
        })
        .collect()
}

/// Peel the hash-join collation-key wrapper so side classification sees the
/// underlying expression. The wrapper stays in place for key evaluation.
fn strip_coll_key(expr: &ExprNode) -> &ExprNode {
    if let ExprNode::Func(func) = expr
        && func.name.eq_ignore_ascii_case("__COLL_KEY")
        && let Some(arg) = func.args.first()
    {
        return strip_coll_key(arg);
    }
    expr
}

fn join_on_is_equijoin(on: &ExprNode, left_schema: &[String], right_schema: &[String]) -> bool {
    match on {
        ExprNode::Binary(bin) if bin.op == Op::Eq => {
            let left = strip_coll_key(&bin.left);
            let right = strip_coll_key(&bin.right);
            matches!(
                (
                    side_in_schema(left, left_schema, right_schema),
                    side_in_schema(right, left_schema, right_schema),
                ),
                (Some(true), Some(false)) | (Some(false), Some(true))
            )
                // Self semi-join: both columns resolve on both sides, so the
                // equality is still the hash key (sides split by operand order).
                || matches!(
                    (left, right),
                    (ExprNode::Column(_), ExprNode::Column(_))
                )
        }
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            join_on_is_equijoin(&bin.left, left_schema, right_schema)
                || join_on_is_equijoin(&bin.right, left_schema, right_schema)
        }
        _ => false,
    }
}

/// Split `ON` into the hash key pair plus the residual conjuncts that must
/// hold for every candidate pair. ExplainInfo byte markers (the decorated
/// semi/anti join info string) are not predicates and are dropped.
fn split_on_conditions<'a>(
    on: &'a ExprNode,
    left_table: &str,
    right_table: &str,
    left_schema: &[String],
    right_schema: &[String],
    tp: JoinType,
) -> Result<(ExprNode, ExprNode, Vec<&'a ExprNode>)> {
    let mut conjuncts = Vec::new();
    on_conjuncts(on, &mut conjuncts);
    let mut key = None;
    let mut residual = Vec::new();
    for conjunct in conjuncts {
        if key.is_none() {
            // A parenthesized table group on either side exposes several table
            // qualifiers, so classify by the child schemas first.
            if let Ok(keys) = split_join_eq_by_schema(conjunct, left_schema, right_schema) {
                key = Some(keys);
                continue;
            }
            if let Ok(keys) = split_join_eq(conjunct, left_table, right_table) {
                key = Some(keys);
                continue;
            }
            // Semi/anti joins produced by subquery rewriting keep outer rows on
            // the left and the subquery on the right; when the subquery reads
            // the same table as one side of the outer join both qualifiers
            // collide, so fall back to the rewritten `eq(outer, inner)` order.
            if tp.is_semi_anti()
                && let Some(keys) = split_semi_operand_eq(conjunct)
            {
                key = Some(keys);
                continue;
            }
        }
        residual.push(conjunct);
    }
    let (left_key, right_key) = match key {
        Some(k) => k,
        None => {
            return Err(Error::unsupported(
                "JOIN ON must compare columns from both tables",
            ));
        }
    };
    Ok((left_key, right_key, residual))
}

/// `true` = accumulated left side, `false` = the right subtree.
///
/// An expression key (`t1.a + 1 = t2.a + 1`) belongs to a side when every
/// column it references resolves there, so expression equijoins hash like
/// plain column keys.
fn side_in_schema(
    expr: &ExprNode,
    left_schema: &[String],
    right_schema: &[String],
) -> Option<bool> {
    let mut columns = Vec::new();
    expr.collect_columns(&mut columns);
    if columns.is_empty() {
        return None;
    }
    let mut side = None;
    for (table, name) in columns {
        let current = side_of_column(table.as_deref(), &name, left_schema, right_schema)?;
        if side.is_some_and(|seen| seen != current) {
            return None;
        }
        side = Some(current);
    }
    side
}

fn side_of_column(
    table: Option<&str>,
    name: &str,
    left_schema: &[String],
    right_schema: &[String],
) -> Option<bool> {
    if let Some(table) = table.filter(|t| !t.is_empty()) {
        if schema_has_table(right_schema, table) {
            return Some(false);
        }
        if schema_has_table(left_schema, table) {
            return Some(true);
        }
        // A derived table / CTE alias (`SELECT * FROM cte dt … ON dt.c = …`)
        // never appears in the child schemas, which only carry the base table
        // qualifiers. Fall through to the output column name, which is what the
        // user-visible alias refers to.
    }
    // Unqualified `ON b1 = a1`: resolve by which side owns the name.
    let in_left = schema_has_column(left_schema, name);
    let in_right = schema_has_column(right_schema, name);
    match (in_left, in_right) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

fn schema_has_column(schema: &[String], column: &str) -> bool {
    schema
        .iter()
        .any(|c| bare_col(c).eq_ignore_ascii_case(column))
}

fn schema_has_table(schema: &[String], table: &str) -> bool {
    schema
        .iter()
        .filter_map(|c| c.rsplit_once('.').map(|(t, _)| t))
        .any(|t| t.eq_ignore_ascii_case(table))
}

fn split_join_eq_by_schema(
    on: &ExprNode,
    left_schema: &[String],
    right_schema: &[String],
) -> Result<(ExprNode, ExprNode)> {
    let ExprNode::Binary(bin) = on else {
        return Err(Error::unsupported("JOIN ON must be equality"));
    };
    if !matches!(bin.op, Op::Eq | Op::NullSafeEq) {
        return Err(Error::unsupported("JOIN ON must be equality"));
    }
    match (
        side_in_schema(strip_coll_key(&bin.left), left_schema, right_schema),
        side_in_schema(strip_coll_key(&bin.right), left_schema, right_schema),
    ) {
        (Some(true), Some(false)) => Ok((*bin.left.clone(), *bin.right.clone())),
        (Some(false), Some(true)) => Ok((*bin.right.clone(), *bin.left.clone())),
        _ => Err(Error::unsupported(
            "JOIN ON must compare columns from both tables",
        )),
    }
}

/// Extract `eq(outer, inner)` in operand order for a rewritten semi/anti join.
fn split_semi_operand_eq(on: &ExprNode) -> Option<(ExprNode, ExprNode)> {
    if let ExprNode::Binary(bin) = on
        && bin.op == Op::LogicAnd
    {
        if let Some(keys) = split_semi_operand_eq(&bin.left) {
            return Some(keys);
        }
        return split_semi_operand_eq(&bin.right);
    }
    let ExprNode::Binary(bin) = on else {
        return None;
    };
    if !matches!(bin.op, Op::Eq | Op::NullSafeEq)
        || !matches!(strip_coll_key(&bin.left), ExprNode::Column(_))
        || !matches!(strip_coll_key(&bin.right), ExprNode::Column(_))
    {
        return None;
    }
    Some((*bin.left.clone(), *bin.right.clone()))
}

fn on_conjuncts<'a>(on: &'a ExprNode, out: &mut Vec<&'a ExprNode>) {
    if let ExprNode::Binary(bin) = on
        && bin.op == Op::LogicAnd
    {
        on_conjuncts(&bin.left, out);
        on_conjuncts(&bin.right, out);
        return;
    }
    if matches!(on, ExprNode::Value(v) if matches!(&v.datum, Datum::Bytes(_))) {
        return;
    }
    out.push(on);
}

/// Owned variant of [`residual_passes`] for streamed probe state.
fn residual_passes_owned(
    residual: &[ExprNode],
    schema: &[String],
    left: &[Datum],
    right: &[Datum],
) -> Result<bool> {
    if residual.is_empty() {
        return Ok(true);
    }
    let row = concat_row(left, right);
    for expr in residual {
        if !row_passes_on(&row, schema, expr)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every residual conjunct must evaluate to true for the candidate pair.
fn residual_passes(
    residual: &[&ExprNode],
    schema: &[String],
    left: &[Datum],
    right: &[Datum],
) -> Result<bool> {
    if residual.is_empty() {
        return Ok(true);
    }
    let row = concat_row(left, right);
    for expr in residual {
        if !row_passes_on(&row, schema, expr)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_trivial_on_true(on: &ExprNode) -> bool {
    matches!(
        on,
        ExprNode::Value(v) if matches!(v.datum, Datum::I64(1) | Datum::U64(1))
    )
}

/// Outer join over a non-equality `ON` (no hash keys): for every preserved
/// row, keep the pairs that satisfy `ON`; when none do, emit the row padded
/// with NULLs for the other side (e.g. `(t1 ⟕ t2) ⟕ (t3 ⟕ t4) ON t2.b = 1`).
fn probe_outer_non_equi(
    tp: JoinType,
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    full_schema: &[String],
    on: &ExprNode,
    left_width: usize,
    right_width: usize,
) -> Result<Vec<Vec<Datum>>> {
    let mut out = Vec::new();
    if tp == JoinType::RightOuter {
        // Hash join chains prepend, so the inner (left) build side matches in
        // reverse insertion order.
        for right in right_rows {
            let mut matched = false;
            for left in left_rows.iter().rev() {
                let row = concat_row(left, right);
                if row_passes_on(&row, full_schema, on)? {
                    matched = true;
                    out.push(row);
                }
            }
            if !matched {
                out.push(concat_row(&vec![Datum::Null; left_width], right));
            }
        }
        return Ok(out);
    }
    for left in left_rows {
        let mut matched = false;
        for right in right_rows.iter().rev() {
            let row = concat_row(left, right);
            if row_passes_on(&row, full_schema, on)? {
                matched = true;
                out.push(row);
            }
        }
        if !matched {
            out.push(concat_row(left, &vec![Datum::Null; right_width]));
        }
    }
    Ok(out)
}

/// Semi/Anti over a non-equality `ON`: cartesian product, then keep the left
/// row itself (Semi: any right row matches; Anti: none does). TiDB evaluates
/// these as an Apply; the emitted schema is still the probe side only.
fn probe_semi_anti_non_equi(
    tp: JoinType,
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    full_schema: &[String],
    on: &ExprNode,
    left_width: usize,
) -> Result<Vec<Vec<Datum>>> {
    let trivial = is_trivial_on_true(on);
    let mut out = Vec::new();
    for left in left_rows {
        let mut matched = trivial && !right_rows.is_empty();
        if !trivial {
            for right in right_rows {
                let mut row = left.clone();
                row.extend(right.iter().cloned());
                if row_passes_on(&row, full_schema, on)? {
                    matched = true;
                    break;
                }
            }
        }
        let keep = match tp {
            JoinType::Semi => matched,
            JoinType::Anti => !matched,
            _ => false,
        };
        if keep {
            out.push(left[..left_width.min(left.len())].to_vec());
        }
    }
    Ok(out)
}

fn filter_rows_by_on(
    rows: Vec<Vec<Datum>>,
    schema: &[String],
    on: &ExprNode,
) -> Result<Vec<Vec<Datum>>> {
    let mut out = Vec::new();
    for row in rows {
        if row_passes_on(&row, schema, on)? {
            out.push(row);
        }
    }
    Ok(out)
}

/// Evaluate a (non-equality) join `ON` predicate against one joined row.
fn row_passes_on(row: &[Datum], schema: &[String], on: &ExprNode) -> Result<bool> {
    // Top-level `Datum::Bytes` conjuncts are EXPLAIN-only join info markers
    // (e.g. `CARTESIAN semi join, other cond:…`), not predicates: evaluate the
    // real conjuncts only so an untyped Bytes marker cannot make `AND` NULL.
    let mut conjuncts = Vec::new();
    on_conjuncts(on, &mut conjuncts);
    for conjunct in conjuncts {
        let v = eval_expr_with_row(conjunct, schema, row)?;
        if v.is_null() {
            return Ok(false);
        }
        let passed = match v {
            Datum::I64(n) => n != 0,
            Datum::U64(n) => n != 0,
            Datum::Bool(b) => b,
            Datum::Bytes(b) => !b.is_empty(),
            _ => false,
        };
        if !passed {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `JOIN ... ON TRUE` is a comma/cross join (string-rewritten UPDATE joins).
fn join_on_is_true(on: &ExprNode) -> bool {
    matches!(on, ExprNode::Value(v) if matches!(v.datum, Datum::I64(n) if n != 0))
}

fn split_join_eq(
    on: &ExprNode,
    left_table: &str,
    right_table: &str,
) -> Result<(ExprNode, ExprNode)> {
    // Peel LogicAnd wrappers that carry an ExplainInfo Bytes marker alongside Eq.
    if let ExprNode::Binary(bin) = on
        && bin.op == Op::LogicAnd
    {
        if let Ok(keys) = split_join_eq(&bin.left, left_table, right_table) {
            return Ok(keys);
        }
        return split_join_eq(&bin.right, left_table, right_table);
    }
    let ExprNode::Binary(bin) = on else {
        return Err(Error::unsupported("JOIN ON must be equality"));
    };
    if !matches!(bin.op, Op::Eq | Op::NullSafeEq) {
        return Err(Error::unsupported("JOIN ON must be equality"));
    }
    // Self semi-join (`select * from t where a in (select b from t)`): both
    // keys carry the same table qualifier, so the sides are the operand order
    // (`from_in` emits `eq(outer, inner)` and `left_table` names the outer).
    if left_table.eq_ignore_ascii_case(right_table)
        && matches!(strip_coll_key(&bin.left), ExprNode::Column(_))
        && matches!(strip_coll_key(&bin.right), ExprNode::Column(_))
    {
        return Ok((*bin.left.clone(), *bin.right.clone()));
    }
    match (
        side_of(&bin.left, left_table, right_table),
        side_of(&bin.right, left_table, right_table),
    ) {
        (Some(true), Some(false)) => Ok((*bin.left.clone(), *bin.right.clone())),
        (Some(false), Some(true)) => Ok((*bin.right.clone(), *bin.left.clone())),
        _ => Err(Error::unsupported(
            "JOIN ON must compare columns from both tables",
        )),
    }
}

/// `true` = accumulated left side, `false` = the new right table.
/// For n-table joins any table other than `right_table` lives on the left.
fn side_of(expr: &ExprNode, _left_table: &str, right_table: &str) -> Option<bool> {
    let ExprNode::Column(col) = strip_coll_key(expr) else {
        return None;
    };
    match col.table.as_deref() {
        Some(table) if table.eq_ignore_ascii_case(right_table) => Some(false),
        Some(_) => Some(true),
        None => None,
    }
}

fn probe_inner(
    probe_rows: &[Vec<Datum>],
    build_rows: &[Vec<Datum>],
    probe_schema: &[String],
    build_schema: &[String],
    probe_key: &ExprNode,
    build_key: &ExprNode,
    residual: &[&ExprNode],
) -> Result<Vec<Vec<Datum>>> {
    let index = build_index(build_rows, build_schema, build_key)?;
    let mut pair_schema = probe_schema.to_vec();
    pair_schema.extend(build_schema.iter().cloned());
    let mut out = Vec::new();
    for probe in probe_rows {
        let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
        if key.is_null() {
            continue;
        }
        for bi in matched_ids(&index, &key, build_rows, build_schema, build_key)? {
            let build = &build_rows[bi];
            if residual_passes(residual, &pair_schema, probe, build)? {
                out.push(concat_row(probe, build));
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn probe_outer(
    outer_rows: &[Vec<Datum>],
    inner_rows: &[Vec<Datum>],
    outer_schema: &[String],
    inner_schema: &[String],
    outer_key: &ExprNode,
    inner_key: &ExprNode,
    residual: &[&ExprNode],
    left_width: usize,
    right_width: usize,
    outer_is_left: bool,
) -> Result<Vec<Vec<Datum>>> {
    let index = build_index(inner_rows, inner_schema, inner_key)?;
    // Row order is always `[left, right]`, even when the outer side is the
    // right input, so the residual schema must follow that order too.
    let pair_schema: Vec<String> = if outer_is_left {
        outer_schema.iter().chain(inner_schema).cloned().collect()
    } else {
        inner_schema.iter().chain(outer_schema).cloned().collect()
    };
    let mut out = Vec::new();
    for outer in outer_rows {
        let key = eval_expr_with_row(outer_key, outer_schema, outer)?;
        let mut matched = false;
        if !key.is_null() {
            for ii in matched_ids(&index, &key, inner_rows, inner_schema, inner_key)? {
                let inner = &inner_rows[ii];
                let (left, right) = if outer_is_left {
                    (outer, inner)
                } else {
                    (inner, outer)
                };
                if !residual_passes(residual, &pair_schema, left, right)? {
                    continue;
                }
                matched = true;
                out.push(concat_row(left, right));
            }
        }
        if !matched {
            out.push(if outer_is_left {
                concat_row(outer, &vec![Datum::Null; right_width])
            } else {
                concat_row(&vec![Datum::Null; left_width], outer)
            });
        }
    }
    Ok(out)
}

/// Outer join whose preserved side is the hash build side. The other side is
/// streamed as probe; build rows nobody matched are appended afterwards.
#[allow(clippy::too_many_arguments)]
fn probe_outer_build_preserved(
    probe_rows: &[Vec<Datum>],
    build_rows: &[Vec<Datum>],
    probe_schema: &[String],
    build_schema: &[String],
    probe_key: &ExprNode,
    build_key: &ExprNode,
    residual: &[&ExprNode],
    left_width: usize,
    right_width: usize,
    build_is_left: bool,
) -> Result<Vec<Vec<Datum>>> {
    let index = build_index(build_rows, build_schema, build_key)?;
    let pair_schema: Vec<String> = if build_is_left {
        build_schema.iter().chain(probe_schema).cloned().collect()
    } else {
        probe_schema.iter().chain(build_schema).cloned().collect()
    };
    let mut matched_build = vec![false; build_rows.len()];
    let mut out = Vec::new();
    for probe in probe_rows {
        let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
        if key.is_null() {
            continue;
        }
        for bi in matched_ids(&index, &key, build_rows, build_schema, build_key)? {
            let build = &build_rows[bi];
            let (left, right) = if build_is_left {
                (build, probe)
            } else {
                (probe, build)
            };
            if !residual_passes(residual, &pair_schema, left, right)? {
                continue;
            }
            matched_build[bi] = true;
            out.push(concat_row(left, right));
        }
    }
    for (bi, build) in build_rows.iter().enumerate() {
        if matched_build[bi] {
            continue;
        }
        out.push(if build_is_left {
            concat_row(build, &vec![Datum::Null; right_width])
        } else {
            concat_row(&vec![Datum::Null; left_width], build)
        });
    }
    Ok(out)
}

fn build_index(
    rows: &[Vec<Datum>],
    schema: &[String],
    key: &ExprNode,
) -> Result<HashMap<String, Vec<usize>>> {
    build_index_ids(rows, schema, key)
}

fn concat_row(left: &[Datum], right: &[Datum]) -> Vec<Datum> {
    let mut row = left.to_vec();
    row.extend_from_slice(right);
    row
}

/// Canonical join-key text. Equality on TIMESTAMP/DATETIME/DATE/string columns
/// follows SQL comparison rules (session-local wall clock), so the hash key
/// must not depend on the `Time` type tag nor on whether the value arrived as
/// a string. Only real values key together: `Time` renders as a local
/// `DATETIME`, and bytes that parse as a timestamp literal share that form.
fn key_text(value: &Datum) -> String {
    match value {
        // A TIME column compares with a `'HH:MM:SS'` string as a time of day.
        Datum::Time(t) if matches!(t.tp, sealdb_types::time::TimeType::Time) => {
            time_of_day_key_text(*t)
        }
        Datum::Time(t) => time_key_text(*t),
        Datum::Bytes(b) => {
            if let Ok(s) = std::str::from_utf8(b) {
                if let Some(number) = sealdb_types::canonical_number_key(s) {
                    return format!("num:{number}");
                }
                if let Ok(t) = sealdb_types::time::parse_timestamp_literal(s) {
                    return time_key_text(t);
                }
                if let Ok(t) = sealdb_types::time::parse_time_literal(s) {
                    return time_of_day_key_text(t);
                }
            }
            format!("{value:?}")
        }
        // Numeric keys compare by value, not representation: a join of
        // `int 0` with `decimal(4,2) 0.00` must match.
        Datum::I64(v) => format!("num:{v}"),
        Datum::U64(v) => format!("num:{v}"),
        // BIT compares numerically with integer/decimal keys, so join it by
        // the big-endian unsigned value rather than its raw byte debug form.
        Datum::Bit(bytes) => {
            let n = bytes
                .iter()
                .fold(0u128, |acc, byte| (acc << 8) | u128::from(*byte));
            format!("num:{n}")
        }
        // YEAR compares (and joins) as its integer value.
        Datum::Year(v) => format!("num:{v}"),
        Datum::F64(v) if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e18 => {
            format!("num:{}", *v as i64)
        }
        Datum::Decimal(d) => {
            let mut s = d.to_string();
            if s.contains('.') {
                while s.ends_with('0') {
                    s.pop();
                }
                if s.ends_with('.') {
                    s.pop();
                }
            }
            if s == "-0" {
                s = "0".to_string();
            }
            format!("num:{s}")
        }
        // ENUM/SET joins by label; the numeric form is added as a secondary
        // key so enum ↔ number comparisons (member index / bitmask) hit too.
        Datum::Enum(e) => key_text(&Datum::Bytes(e.label.clone())),
        _ => format!("{value:?}"),
    }
}

/// Hash keys a build-side value is indexed under. ENUM/SET are indexed by
/// both their label and their numeric form so `enum_col = int_col` matches
/// while enum ↔ enum still compares labels (verified before a pair is joined).
fn index_keys(value: &Datum) -> Vec<String> {
    match value {
        Datum::Enum(e) => vec![
            key_text(&Datum::Bytes(e.label.clone())),
            format!("num:{}", e.number),
        ],
        other => vec![key_text(other)],
    }
}

/// Hash keys to look up for a probe value (same forms as `index_keys`).
fn probe_keys(value: &Datum) -> Vec<String> {
    index_keys(value)
}

/// Unique build-row offsets whose join key may equal `key`. ENUM/SET probes
/// re-check SQL equality so enum labels from different declarations never
/// join just because their member indexes coincide.
fn matched_ids(
    index: &HashMap<String, Vec<usize>>,
    key: &Datum,
    build_rows: &[Vec<Datum>],
    build_schema: &[String],
    build_key: &ExprNode,
) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for k in probe_keys(key) {
        let Some(ids) = index.get(&k) else {
            continue;
        };
        for &i in ids {
            if !seen.insert(i) {
                continue;
            }
            if matches!(key, Datum::Enum(_)) {
                let build_value = eval_expr_with_row(build_key, build_schema, &build_rows[i])?;
                if !sealdb_expression::datum_sql_eq(key, &build_value)? {
                    continue;
                }
            }
            out.push(i);
        }
    }
    Ok(out)
}

/// Canonical time-of-day key (a TIME value, or a `'HH:MM:SS'` literal).
fn time_of_day_key_text(t: sealdb_types::time::Time) -> String {
    format!(
        "tod:{:02}:{:02}:{:02}.{:06}",
        t.hour, t.minute, t.second, t.micro
    )
}

fn time_key_text(mut t: sealdb_types::time::Time) -> String {
    if matches!(t.tp, sealdb_types::time::TimeType::Timestamp)
        && let Ok(local) = sealdb_expression::utc_to_session_local(t)
    {
        t = local;
    }
    format!(
        "time:{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}",
        t.year, t.month, t.day, t.hour, t.minute, t.second, t.micro
    )
}

/// Join-side index pairs for DML. `None` marks an unmatched outer row so UPDATE /
/// DELETE can skip that side. CROSS JOIN returns the full cartesian of indices.
pub(crate) fn hash_join_pairs(
    join: &Join,
    left_schema: &[String],
    right_schema: &[String],
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
) -> Result<Vec<(Option<usize>, Option<usize>)>> {
    if join.tp == JoinType::Cross || join_on_is_true(&join.on) {
        let mut out = Vec::with_capacity(left_rows.len().saturating_mul(right_rows.len()));
        for i in 0..left_rows.len() {
            for j in 0..right_rows.len() {
                out.push((Some(i), Some(j)));
            }
        }
        return Ok(out);
    }
    let left_q = qualify_schema(left_schema, &join.left.name);
    let right_q = qualify_schema(right_schema, &join.right.name);
    // An inner join whose `ON` has no cross-table equality (`ON (a.k = 'x')`
    // from a flattened derived-table arm) is a filtered cross product: pair
    // every row and let the caller evaluate the `ON` conjuncts.
    let (left_key, right_key) = match split_join_eq(&join.on, &join.left.name, &join.right.name)
        .or_else(|err| {
            if join.tp.is_semi_anti() {
                split_semi_operand_eq(&join.on).ok_or(err)
            } else {
                Err(err)
            }
        }) {
        Ok(keys) => keys,
        Err(_) if join.tp == JoinType::Inner => {
            let mut out = Vec::with_capacity(left_rows.len().saturating_mul(right_rows.len()));
            for i in 0..left_rows.len() {
                for j in 0..right_rows.len() {
                    out.push((Some(i), Some(j)));
                }
            }
            return Ok(out);
        }
        Err(err) => return Err(err),
    };
    match join.tp {
        JoinType::Inner => probe_inner_pairs(
            left_rows, right_rows, &left_q, &right_q, &left_key, &right_key,
        )
        .map(|pairs| pairs.into_iter().map(|(l, r)| (Some(l), Some(r))).collect()),
        JoinType::LeftOuter => probe_outer_pairs(
            left_rows, right_rows, &left_q, &right_q, &left_key, &right_key, true,
        ),
        JoinType::RightOuter => probe_outer_pairs(
            right_rows, left_rows, &right_q, &left_q, &right_key, &left_key, false,
        ),
        JoinType::Cross => unreachable!("cross join pairs handled above"),
        JoinType::Semi => probe_semi_pairs(
            left_rows, right_rows, &left_q, &right_q, &left_key, &right_key, true,
        ),
        JoinType::Anti => probe_semi_pairs(
            left_rows, right_rows, &left_q, &right_q, &left_key, &right_key, false,
        ),
    }
}

/// Semi (`matched`) / anti (`!matched`) DML pairs keep the left index only.
fn probe_semi_pairs(
    left_rows: &[Vec<Datum>],
    right_rows: &[Vec<Datum>],
    left_schema: &[String],
    right_schema: &[String],
    left_key: &ExprNode,
    right_key: &ExprNode,
    matched: bool,
) -> Result<Vec<(Option<usize>, Option<usize>)>> {
    let index = build_index_ids(right_rows, right_schema, right_key)?;
    let mut out = Vec::new();
    for (left_i, left) in left_rows.iter().enumerate() {
        let key = eval_expr_with_row(left_key, left_schema, left)?;
        let hit = !key.is_null() && index.contains_key(&key_text(&key));
        if hit == matched {
            out.push((Some(left_i), None));
        }
    }
    Ok(out)
}

/// Inner-join `(probe_i, build_i)` pairs using the same hash index as `probe_inner`.
fn probe_inner_pairs(
    probe_rows: &[Vec<Datum>],
    build_rows: &[Vec<Datum>],
    probe_schema: &[String],
    build_schema: &[String],
    probe_key: &ExprNode,
    build_key: &ExprNode,
) -> Result<Vec<(usize, usize)>> {
    let index = build_index_ids(build_rows, build_schema, build_key)?;
    let mut out = Vec::new();
    for (probe_i, probe) in probe_rows.iter().enumerate() {
        let key = eval_expr_with_row(probe_key, probe_schema, probe)?;
        if key.is_null() {
            continue;
        }
        for bi in matched_ids(&index, &key, build_rows, build_schema, build_key)? {
            out.push((probe_i, bi));
        }
    }
    Ok(out)
}

/// Left or right outer pairs. Unmatched outer rows use `None` on the inner side.
fn probe_outer_pairs(
    outer_rows: &[Vec<Datum>],
    inner_rows: &[Vec<Datum>],
    outer_schema: &[String],
    inner_schema: &[String],
    outer_key: &ExprNode,
    inner_key: &ExprNode,
    outer_is_left: bool,
) -> Result<Vec<(Option<usize>, Option<usize>)>> {
    let index = build_index_ids(inner_rows, inner_schema, inner_key)?;
    let mut out = Vec::new();
    for (outer_i, outer) in outer_rows.iter().enumerate() {
        let key = eval_expr_with_row(outer_key, outer_schema, outer)?;
        let mut matched = false;
        if !key.is_null() {
            for inner_i in matched_ids(&index, &key, inner_rows, inner_schema, inner_key)? {
                matched = true;
                out.push(if outer_is_left {
                    (Some(outer_i), Some(inner_i))
                } else {
                    (Some(inner_i), Some(outer_i))
                });
            }
        }
        if !matched {
            out.push(if outer_is_left {
                (Some(outer_i), None)
            } else {
                (None, Some(outer_i))
            });
        }
    }
    Ok(out)
}

/// Hash index from join-key text to row offsets (for DML pair probes).
fn build_index_ids(
    rows: &[Vec<Datum>],
    schema: &[String],
    key: &ExprNode,
) -> Result<HashMap<String, Vec<usize>>> {
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let value = eval_expr_with_row(key, schema, row)?;
        if value.is_null() {
            continue;
        }
        for k in index_keys(&value) {
            index.entry(k).or_default().push(i);
        }
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::exec::{Executor, VecExec};
    use sealdb_parser::ast::ddl::TableName;
    use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr};

    fn inner_join() -> Join {
        Join {
            left: TableName::new(None, "t1"),
            right: TableName::new(None, "t2"),
            tp: JoinType::Inner,
            on: ExprNode::Binary(BinaryOpExpr {
                op: Op::Eq,
                left: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some("t1".to_string()),
                    name: "id".to_string(),
                })),
                right: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some("t2".to_string()),
                    name: "id".to_string(),
                })),
                single_cnf_item: false,
            }),
            using_cols: Vec::new(),
            natural: false,
            straight: false,
        }
    }

    #[test]
    fn test_hash_join_spill_matches_in_memory() {
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"y".to_vec())],
            vec![Datum::I64(9), Datum::Bytes(b"z".to_vec())],
        ];
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let mut mem = HashJoinV1Exec::new(
            inner_join(),
            Box::new(VecExec::new(left_schema.clone(), left_rows.clone())),
            Box::new(VecExec::new(right_schema.clone(), right_rows.clone())),
        )
        .with_mem_limit(usize::MAX);
        mem.open().unwrap();
        let mem_chunk = mem.next().unwrap().unwrap();
        let mut spilled = HashJoinV1Exec::new(
            inner_join(),
            Box::new(VecExec::new(left_schema, left_rows)),
            Box::new(VecExec::new(right_schema, right_rows)),
        )
        .with_mem_limit(1);
        spilled.open().unwrap();
        let spilled_chunk = spilled.next().unwrap().unwrap();
        assert!(spilled.spilled());
        let mut mem_out = (0..mem_chunk.num_rows())
            .map(|i| mem_chunk.get_row(i))
            .collect::<Vec<_>>();
        let mut spilled_out = (0..spilled_chunk.num_rows())
            .map(|i| spilled_chunk.get_row(i))
            .collect::<Vec<_>>();
        mem_out.sort_by(|a, b| a[0].compare(&b[0]));
        spilled_out.sort_by(|a, b| a[0].compare(&b[0]));
        assert_eq!(mem_out, spilled_out);
        assert_eq!(mem_out.len(), 2);
    }

    #[test]
    fn test_hash_join_recursive_spill_with_duplicates() {
        let left_rows = (0..40)
            .map(|i| {
                vec![
                    Datum::I64(i % 5),
                    Datum::Bytes(format!("l{i}").into_bytes()),
                ]
            })
            .collect::<Vec<_>>();
        let right_rows = (0..40)
            .map(|i| {
                vec![
                    Datum::I64(i % 5),
                    Datum::Bytes(format!("r{i}").into_bytes()),
                ]
            })
            .collect::<Vec<_>>();
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let collect = |mut join: HashJoinV1Exec| {
            join.open().unwrap();
            let mut rows = Vec::new();
            while let Some(chunk) = join.next().unwrap() {
                for i in 0..chunk.num_rows() {
                    rows.push(chunk.get_row(i));
                }
            }
            rows
        };
        let mut mem = collect(
            HashJoinV1Exec::new(
                inner_join(),
                Box::new(VecExec::new(left_schema.clone(), left_rows.clone())),
                Box::new(VecExec::new(right_schema.clone(), right_rows.clone())),
            )
            .with_mem_limit(usize::MAX),
        );
        let mut spilled = HashJoinV1Exec::new(
            inner_join(),
            Box::new(VecExec::new(left_schema, left_rows)),
            Box::new(VecExec::new(right_schema, right_rows)),
        )
        .with_mem_limit(5);
        spilled.open().unwrap();
        assert!(spilled.spilled());
        let mut spilled_rows = Vec::new();
        while let Some(chunk) = spilled.next().unwrap() {
            for i in 0..chunk.num_rows() {
                spilled_rows.push(chunk.get_row(i));
            }
        }
        mem.sort_by_key(|row| format!("{row:?}"));
        spilled_rows.sort_by_key(|row| format!("{row:?}"));
        assert_eq!(mem.len(), 5 * 8 * 8);
        assert_eq!(mem, spilled_rows);
    }

    fn join_of(tp: JoinType) -> Join {
        let mut join = inner_join();
        join.tp = tp;
        join
    }

    #[test]
    fn test_semi_and_anti_emit_left_only() {
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(1), Datum::Bytes(b"z".to_vec())],
            vec![Datum::I64(9), Datum::Bytes(b"y".to_vec())],
        ];
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let mut semi = HashJoinV1Exec::new(
            join_of(JoinType::Semi),
            Box::new(VecExec::new(left_schema.clone(), left_rows.clone())),
            Box::new(VecExec::new(right_schema.clone(), right_rows.clone())),
        );
        semi.open().unwrap();
        let chunk = semi.next().unwrap().unwrap();
        assert_eq!(semi.schema(), &["id".to_string(), "name".to_string()]);
        assert_eq!(chunk.num_rows(), 1);
        assert_eq!(
            chunk.get_row(0),
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())]
        );
        let mut anti = HashJoinV1Exec::new(
            join_of(JoinType::Anti),
            Box::new(VecExec::new(left_schema, left_rows)),
            Box::new(VecExec::new(right_schema, right_rows)),
        );
        anti.open().unwrap();
        let chunk = anti.next().unwrap().unwrap();
        assert_eq!(chunk.num_rows(), 1);
        assert_eq!(
            chunk.get_row(0),
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())]
        );
    }

    struct ChunkedExec {
        schema: Vec<String>,
        chunks: Vec<Vec<Vec<Datum>>>,
        idx: usize,
    }

    impl ChunkedExec {
        fn new(schema: Vec<String>, rows: Vec<Vec<Datum>>, chunk_size: usize) -> Self {
            Self {
                schema,
                chunks: rows.chunks(chunk_size).map(|c| c.to_vec()).collect(),
                idx: 0,
            }
        }
    }

    impl Executor for ChunkedExec {
        fn open(&mut self) -> Result<()> {
            self.idx = 0;
            Ok(())
        }

        fn next(&mut self) -> Result<Option<Chunk>> {
            if self.idx >= self.chunks.len() {
                return Ok(None);
            }
            let rows = &self.chunks[self.idx];
            self.idx += 1;
            let mut chunk = Chunk::new(self.schema.len(), rows.len());
            for row in rows {
                chunk.append_row(row.clone());
            }
            Ok(Some(chunk))
        }

        fn close(&mut self) -> Result<()> {
            Ok(())
        }

        fn schema(&self) -> &[String] {
            &self.schema
        }
    }

    fn drain_rows(exec: &mut dyn Executor) -> Vec<Vec<Datum>> {
        let mut rows = Vec::new();
        while let Some(chunk) = exec.next().unwrap() {
            for i in 0..chunk.num_rows() {
                rows.push(chunk.get_row(i));
            }
        }
        rows
    }

    #[test]
    fn test_stream_probe_emits_one_chunk_per_probe_chunk() {
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
            vec![Datum::I64(4), Datum::Bytes(b"d".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(1), Datum::Bytes(b"y".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"z".to_vec())],
        ];
        let mut join = HashJoinV1Exec::new(
            inner_join(),
            Box::new(ChunkedExec::new(left_schema, left_rows, 2)),
            Box::new(VecExec::new(right_schema, right_rows)),
        );
        join.open().unwrap();
        let c1 = join.next().unwrap().unwrap();
        assert_eq!(c1.num_rows(), 2);
        assert_eq!(
            c1.get_row(0),
            vec![
                Datum::I64(1),
                Datum::Bytes(b"a".to_vec()),
                Datum::I64(1),
                Datum::Bytes(b"x".to_vec())
            ]
        );
        assert_eq!(
            c1.get_row(1),
            vec![
                Datum::I64(1),
                Datum::Bytes(b"a".to_vec()),
                Datum::I64(1),
                Datum::Bytes(b"y".to_vec())
            ]
        );
        let c2 = join.next().unwrap().unwrap();
        assert_eq!(c2.num_rows(), 1);
        assert_eq!(
            c2.get_row(0),
            vec![
                Datum::I64(3),
                Datum::Bytes(b"c".to_vec()),
                Datum::I64(3),
                Datum::Bytes(b"z".to_vec())
            ]
        );
        assert!(join.next().unwrap().is_none());
        assert!(!join.spilled());
    }

    #[test]
    fn test_stream_left_outer_preserved_build_and_tail() {
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(2), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(1), Datum::Bytes(b"y".to_vec())],
        ];
        let mut join = HashJoinV1Exec::new(
            join_of(JoinType::LeftOuter),
            Box::new(ChunkedExec::new(left_schema, left_rows, 1)),
            Box::new(ChunkedExec::new(right_schema, right_rows, 1)),
        )
        .with_build_left(Some(true));
        join.open().unwrap();
        let rows = drain_rows(&mut join);
        assert_eq!(
            rows,
            vec![
                vec![
                    Datum::I64(2),
                    Datum::Bytes(b"b".to_vec()),
                    Datum::I64(2),
                    Datum::Bytes(b"x".to_vec())
                ],
                vec![
                    Datum::I64(1),
                    Datum::Bytes(b"a".to_vec()),
                    Datum::I64(1),
                    Datum::Bytes(b"y".to_vec())
                ],
                vec![
                    Datum::I64(3),
                    Datum::Bytes(b"c".to_vec()),
                    Datum::Null,
                    Datum::Null
                ],
            ]
        );
    }

    #[test]
    fn test_stream_semi_and_anti_match_materialized() {
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::Null, Datum::Bytes(b"n".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(1), Datum::Bytes(b"y".to_vec())],
            vec![Datum::I64(9), Datum::Bytes(b"z".to_vec())],
        ];
        for tp in [JoinType::Semi, JoinType::Anti] {
            let schema = left_schema.clone();
            let rows = left_rows.clone();
            let mut streamed = HashJoinV1Exec::new(
                join_of(tp),
                Box::new(ChunkedExec::new(schema.clone(), rows.clone(), 1)),
                Box::new(VecExec::new(right_schema.clone(), right_rows.clone())),
            );
            streamed.open().unwrap();
            let streamed_rows = drain_rows(&mut streamed);
            let mut materialized = HashJoinV1Exec::new(
                join_of(tp),
                Box::new(VecExec::new(schema, rows)),
                Box::new(VecExec::new(right_schema.clone(), right_rows.clone())),
            )
            .with_mem_limit(1);
            materialized.open().unwrap();
            let materialized_rows = drain_rows(&mut materialized);
            // Spill partitions reorder rows; compare as multisets.
            let mut a = streamed_rows;
            let mut b = materialized_rows;
            a.sort_by(|x, y| x[0].compare(&y[0]));
            b.sort_by(|x, y| x[0].compare(&y[0]));
            assert_eq!(a, b, "{tp:?}");
        }
    }

    #[test]
    fn test_stream_right_outer_null_pads_probe() {
        let left_schema = vec!["id".to_string(), "name".to_string()];
        let right_schema = vec!["id".to_string(), "tag".to_string()];
        let left_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
        ];
        let right_rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"x".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"y".to_vec())],
        ];
        let mut join = HashJoinV1Exec::new(
            join_of(JoinType::RightOuter),
            Box::new(ChunkedExec::new(left_schema, left_rows, 1)),
            Box::new(ChunkedExec::new(right_schema, right_rows, 1)),
        )
        .with_build_left(Some(true));
        join.open().unwrap();
        let rows = drain_rows(&mut join);
        assert_eq!(
            rows,
            vec![
                vec![
                    Datum::I64(1),
                    Datum::Bytes(b"a".to_vec()),
                    Datum::I64(1),
                    Datum::Bytes(b"x".to_vec())
                ],
                vec![
                    Datum::Null,
                    Datum::Null,
                    Datum::I64(3),
                    Datum::Bytes(b"y".to_vec())
                ],
            ]
        );
    }
}
