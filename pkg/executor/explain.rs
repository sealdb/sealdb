use crate::internal::exec::Executor;
use sealdb_errno::Result;
use sealdb_parser::ast::ExplainFormat;
use sealdb_planner::PhysicalPlan;
use sealdb_planner::core::explain::{
    begin_scan_stats, explain_analyze_result, explain_result, take_scan_stats,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::time::Instant;

pub struct ExplainExec {
    format: ExplainFormat,
    plan: PhysicalPlan,
    analyze: bool,
    child: Option<Box<dyn Executor>>,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    emitted: bool,
    /// Statement text for `FORMAT='hint'`: the plan hints are followed by the
    /// hints the query was written with.
    hint_text: String,
}

impl ExplainExec {
    pub fn new(format: ExplainFormat, plan: PhysicalPlan, hint_text: String) -> Self {
        Self {
            format,
            plan,
            analyze: false,
            child: None,
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
            hint_text,
        }
    }

    pub fn with_analyze(
        format: ExplainFormat,
        plan: PhysicalPlan,
        child: Box<dyn Executor>,
        hint_text: String,
    ) -> Self {
        Self {
            format,
            plan,
            analyze: true,
            child: Some(child),
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
            hint_text,
        }
    }
}

impl Executor for ExplainExec {
    fn open(&mut self) -> Result<()> {
        let (columns, rows) = if self.analyze {
            let mut child = self
                .child
                .take()
                .expect("EXPLAIN ANALYZE requires a child executor");
            let start = Instant::now();
            begin_scan_stats();
            child.open()?;
            let mut act_rows = 0usize;
            while let Some(chunk) = child.next()? {
                act_rows += chunk.num_rows();
            }
            child.close()?;
            let scan_stats = take_scan_stats();
            let elapsed = start.elapsed();
            explain_analyze_result(
                &self.plan,
                self.format,
                act_rows,
                &scan_stats,
                elapsed,
                &self.hint_text,
            )
        } else {
            explain_result(&self.plan, self.format, &self.hint_text)
        };
        self.schema = columns;
        self.rows = rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|s| Datum::Bytes(s.into_bytes()))
                    .collect()
            })
            .collect();
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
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
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}
