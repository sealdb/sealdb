// StreamAgg: ordered streaming aggregation. Scalar aggregation (no GROUP BY)
// and sorted GROUP BY consume the child one row at a time and emit each group
// as soon as its key changes, without materializing the full input. Reuses the
// HashAgg executor's output/finalization logic via the streaming mode.
// Completeness wave: pipelined partial aggs.
use super::HashAggExec;
use crate::internal::exec::Executor;
use crate::join::apply::SubqueryEvalCtx;
use sealdb_errno::Result;
use sealdb_parser::ast::SelectStmt;
use sealdb_util::chunk::Chunk;

pub struct StreamAggExec {
    inner: HashAggExec,
}

impl StreamAggExec {
    pub fn new(select: &SelectStmt, child: Box<dyn Executor>) -> Result<Self> {
        Ok(Self {
            inner: HashAggExec::new(select, child)?.into_streaming(),
        })
    }

    pub(crate) fn with_subquery(mut self, subquery: SubqueryEvalCtx) -> Self {
        self.inner = self.inner.with_subquery(subquery);
        self
    }

    pub(crate) fn with_group_collations(
        mut self,
        modes: Vec<sealdb_util::collate::CollateMode>,
    ) -> Self {
        self.inner = self.inner.with_group_collations(modes);
        self
    }

    pub(crate) fn with_agg_collations(
        mut self,
        modes: Vec<Vec<sealdb_util::collate::CollateMode>>,
    ) -> Self {
        self.inner = self.inner.with_agg_collations(modes);
        self
    }

    pub(crate) fn agg_specs(&self) -> &[sealdb_parser::ast::expressions::FuncCallExpr] {
        self.inner.agg_specs()
    }

    /// ORDER BY-only columns, exposed as extra first-row outputs.
    pub(crate) fn with_order_columns(mut self, columns: &[String]) -> Self {
        self.inner = self.inner.with_order_columns(columns);
        self
    }
}

impl Executor for StreamAggExec {
    fn open(&mut self) -> Result<()> {
        self.inner.open()
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        self.inner.next()
    }

    fn close(&mut self) -> Result<()> {
        self.inner.close()
    }

    fn schema(&self) -> &[String] {
        self.inner.schema()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::exec::Executor;
    use sealdb_errno::Result;
    use sealdb_parser::Parser;
    use sealdb_types::Datum;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ChunkedInput {
        schema: Vec<String>,
        chunks: Vec<Vec<Vec<Datum>>>,
        idx: usize,
        pulled: Arc<AtomicUsize>,
    }

    impl ChunkedInput {
        fn new(
            schema: Vec<String>,
            rows: Vec<Vec<Datum>>,
            chunk_size: usize,
            pulled: Arc<AtomicUsize>,
        ) -> Self {
            let chunks = rows.chunks(chunk_size).map(|c| c.to_vec()).collect();
            Self {
                schema,
                chunks,
                idx: 0,
                pulled,
            }
        }
    }

    impl Executor for ChunkedInput {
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
            self.pulled.fetch_add(1, Ordering::SeqCst);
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

    fn parse_select(sql: &str) -> SelectStmt {
        Parser::new()
            .parse_one_stmt(sql)
            .unwrap()
            .as_select()
            .cloned()
            .unwrap()
    }

    fn drain(exec: &mut StreamAggExec) -> Vec<Vec<Datum>> {
        let mut out = Vec::new();
        while let Some(chunk) = exec.next().unwrap() {
            for i in 0..chunk.num_rows() {
                out.push(chunk.get_row(i));
            }
        }
        out
    }

    #[test]
    fn test_stream_agg_groups_across_chunks_without_open_materialization() {
        let schema = vec!["id".to_string(), "name".to_string()];
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(4), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(5), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(6), Datum::Bytes(b"c".to_vec())],
        ];
        let pulled = Arc::new(AtomicUsize::new(0));
        let child = ChunkedInput::new(schema, rows, 2, Arc::clone(&pulled));
        let select = parse_select("SELECT name, COUNT(*), MIN(id), MAX(id) FROM t GROUP BY name");
        let mut agg = StreamAggExec::new(&select, Box::new(child)).unwrap();
        agg.open().unwrap();
        assert_eq!(
            pulled.load(Ordering::SeqCst),
            0,
            "open must not consume the child"
        );
        let out = drain(&mut agg);
        assert_eq!(
            out,
            vec![
                vec![
                    Datum::Bytes(b"a".to_vec()),
                    Datum::I64(3),
                    Datum::I64(1),
                    Datum::I64(3)
                ],
                vec![
                    Datum::Bytes(b"b".to_vec()),
                    Datum::I64(2),
                    Datum::I64(4),
                    Datum::I64(5)
                ],
                vec![
                    Datum::Bytes(b"c".to_vec()),
                    Datum::I64(1),
                    Datum::I64(6),
                    Datum::I64(6)
                ],
            ]
        );
    }

    #[test]
    fn test_stream_agg_scalar_and_empty_input() {
        let schema = vec!["id".to_string()];
        let select = parse_select("SELECT COUNT(*), MIN(id) FROM t");
        let pulled = Arc::new(AtomicUsize::new(0));
        let child = ChunkedInput::new(
            schema.clone(),
            vec![
                vec![Datum::I64(1)],
                vec![Datum::I64(2)],
                vec![Datum::I64(3)],
            ],
            2,
            Arc::clone(&pulled),
        );
        let mut agg = StreamAggExec::new(&select, Box::new(child)).unwrap();
        agg.open().unwrap();
        assert_eq!(
            pulled.load(Ordering::SeqCst),
            0,
            "open must not consume the child"
        );
        assert_eq!(drain(&mut agg), vec![vec![Datum::I64(3), Datum::I64(1)]]);

        let empty = ChunkedInput::new(schema, Vec::new(), 2, Arc::new(AtomicUsize::new(0)));
        let mut agg = StreamAggExec::new(&select, Box::new(empty)).unwrap();
        agg.open().unwrap();
        assert_eq!(drain(&mut agg), vec![vec![Datum::I64(0), Datum::Null]]);
    }

    #[test]
    fn test_stream_agg_emits_many_groups_in_bounded_chunks() {
        let schema = vec!["id".to_string()];
        let rows: Vec<Vec<Datum>> = (0..2500i64).map(|i| vec![Datum::I64(i)]).collect();
        let pulled = Arc::new(AtomicUsize::new(0));
        let child = ChunkedInput::new(schema, rows, 128, Arc::clone(&pulled));
        let select = parse_select("SELECT id, COUNT(*) FROM t GROUP BY id");
        let mut agg = StreamAggExec::new(&select, Box::new(child)).unwrap();
        agg.open().unwrap();
        assert_eq!(
            pulled.load(Ordering::SeqCst),
            0,
            "open must not consume the child"
        );

        let first = agg.next().unwrap().unwrap();
        assert_eq!(first.num_rows(), 1024);
        assert_eq!(first.get_row(0)[0], Datum::I64(0));
        assert_eq!(first.get_row(1023)[0], Datum::I64(1023));
        let second = agg.next().unwrap().unwrap();
        assert_eq!(second.num_rows(), 1024);
        assert_eq!(second.get_row(0)[0], Datum::I64(1024));
        let third = agg.next().unwrap().unwrap();
        assert_eq!(third.num_rows(), 452);
        assert_eq!(third.get_row(0)[0], Datum::I64(2048));
        assert!(agg.next().unwrap().is_none());
    }
}
