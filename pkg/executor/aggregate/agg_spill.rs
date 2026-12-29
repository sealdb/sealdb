// HashAgg/HashJoin spill helpers: partition input rows by key into on-disk files.
// HashAgg re-partitions oversized partitions recursively (bounded depth) in
// `agg_hash_executor.rs`; HashJoin keeps a single partition round.
// Completeness wave: parallel workers, partial-agg state serialization.
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_util::chunk::{DataInDiskByRows, SPILL_PARTITION_NUM, partition_index};

pub fn new_partitions() -> Result<Vec<DataInDiskByRows>> {
    (0..SPILL_PARTITION_NUM)
        .map(|_| DataInDiskByRows::new())
        .collect()
}

pub fn add_to_partition(
    files: &mut [DataInDiskByRows],
    keys: &[Datum],
    row: &[Datum],
) -> Result<()> {
    let idx = partition_index(keys, files.len());
    files[idx].add_row(row)
}
