use crate::internal::exec::Executor;
use crate::join::apply::SubqueryEvalCtx;
use sealdb_errno::Result;
use sealdb_expression::eval_expr_with_row;
use sealdb_parser::ast::ExprNode;
use sealdb_util::chunk::Chunk;

pub struct ProjectionExec {
    exprs: Vec<ExprNode>,
    names: Vec<String>,
    child: Box<dyn Executor>,
    subquery: Option<SubqueryEvalCtx>,
    opened: bool,
    /// Window plans emit the SELECT-list columns already; re-emit them as-is
    /// instead of re-evaluating window expressions outside `WindowExec`.
    passthrough: bool,
    /// Keep only the leading columns (drops an aggregate's ORDER BY-only
    /// trailing outputs, TiDB trims them in a Projection above the Sort).
    trim: bool,
    /// When non-zero, resolve the kept names at `open` from the child schema:
    /// an aggregate with `*` only materializes its columns at open, so the
    /// build-time schema cannot count them.
    trim_added: usize,
}

impl ProjectionExec {
    pub fn new(exprs: Vec<ExprNode>, names: Vec<String>, child: Box<dyn Executor>) -> Self {
        Self {
            exprs,
            names,
            child,
            subquery: None,
            opened: false,
            passthrough: false,
            trim: false,
            trim_added: 0,
        }
    }

    /// Projection over a `Window` plan: `WindowExec` already produced exactly the
    /// SELECT-list columns, so only the output names are replaced.
    pub fn passthrough(names: Vec<String>, child: Box<dyn Executor>) -> Self {
        Self {
            exprs: Vec::new(),
            names,
            child,
            subquery: None,
            opened: false,
            passthrough: true,
            trim: false,
            trim_added: 0,
        }
    }

    /// Keep only the first `names.len()` child columns: the Sort/TopN above an
    /// aggregate consumes ORDER BY-only trailing outputs, then trims them.
    pub(crate) fn trim_trailing(names: Vec<String>, child: Box<dyn Executor>) -> Self {
        Self {
            exprs: Vec::new(),
            names,
            child,
            subquery: None,
            opened: false,
            passthrough: false,
            trim: true,
            trim_added: 0,
        }
    }

    /// `trim_trailing` for an aggregate whose `*` expands only at `open`: the
    /// trailing ORDER BY-only columns are counted against the opened schema.
    pub(crate) fn trim_trailing_dynamic(added: usize, child: Box<dyn Executor>) -> Self {
        Self {
            exprs: Vec::new(),
            names: Vec::new(),
            child,
            subquery: None,
            opened: false,
            passthrough: false,
            trim: true,
            trim_added: added,
        }
    }

    /// Attach Apply-style subquery evaluation for SELECT-list scalar subqueries.
    pub(crate) fn with_subquery(mut self, subquery: SubqueryEvalCtx) -> Self {
        self.subquery = Some(subquery);
        self
    }
}

impl Executor for ProjectionExec {
    fn open(&mut self) -> Result<()> {
        self.opened = true;
        self.child.open()?;
        if self.trim_added > 0 {
            let schema = self.child.schema();
            let keep = schema.len().saturating_sub(self.trim_added);
            self.names = schema[..keep].to_vec();
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.passthrough {
            return self.child.next();
        }
        if self.trim {
            let Some(input) = self.child.next()? else {
                return Ok(None);
            };
            let width = self.names.len();
            let mut chunk = Chunk::new(width, input.num_rows());
            for i in 0..input.num_rows() {
                let row = input.get_row(i);
                chunk.append_row(row[..width.min(row.len())].to_vec());
            }
            return Ok(Some(chunk));
        }
        let Some(input) = self.child.next()? else {
            return Ok(None);
        };
        let schema = self.child.schema();
        let mut chunk = Chunk::new(self.exprs.len(), input.num_rows());
        for i in 0..input.num_rows() {
            let row = input.get_row(i);
            let projected = sealdb_expression::with_field_list_column_context(|| {
                if let Some(subquery) = &mut self.subquery {
                    self.exprs
                        .iter()
                        .map(|expr| subquery.eval(expr, schema, &row))
                        .collect::<Result<Vec<_>>>()
                } else {
                    self.exprs
                        .iter()
                        .map(|expr| eval_expr_with_row(expr, schema, &row))
                        .collect::<Result<Vec<_>>>()
                }
            })?;
            chunk.append_row(projected);
        }
        Ok(Some(chunk))
    }

    fn close(&mut self) -> Result<()> {
        self.opened = false;
        self.child.close()
    }

    fn schema(&self) -> &[String] {
        &self.names
    }
}
