// parallel sort workers (TiDB pkg/executor/sortexec/parallel_sort_worker.go).
// Completeness wave / not this feature: chunk-channel fetcher, parallel spill helper.
use crate::sortexec::sort::{compare_rows, with_order_specs};
use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_expression::{collation_mode, with_collation};
use sealdb_parser::ast::ByItem;
use sealdb_types::Datum;
use sealdb_util::collate::CollateMode;
use std::thread;

pub fn sort_concurrency() -> usize {
    std::env::var("SEALDB_SORT_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n: &usize| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .clamp(1, 8)
        })
}

pub fn parallel_sort_rows(
    rows: &mut Vec<Vec<Datum>>,
    by: &[ByItem],
    schema: &[String],
) -> Result<()> {
    parallel_sort_rows_with(rows, by, schema, sort_concurrency())
}

pub fn parallel_sort_rows_with(
    rows: &mut Vec<Vec<Datum>>,
    by: &[ByItem],
    schema: &[String],
    concurrency: usize,
) -> Result<()> {
    let workers = concurrency.max(1).min(rows.len().max(1));
    if workers <= 1 || rows.len() <= 1 {
        rows.sort_by(|a, b| compare_rows(a, b, by, schema));
        return Ok(());
    }
    // TiDB's sort workers receive whole input chunks; a result smaller than
    // one default chunk (1024 rows) is sorted by a single worker with Go's
    // `slices.SortFunc` (pdqsort). Mirroring that ordering matters for tied
    // ORDER BY keys, where Go's unstable pdqsort permutes equal rows
    // differently from Rust's stable sort.
    if rows.len() <= 1024 {
        go_pdqsort(rows, |a, b| compare_rows(a, b, by, schema));
        return Ok(());
    }
    let chunk_len = rows.len().div_ceil(workers);
    let mut parts = Vec::with_capacity(workers);
    while !rows.is_empty() {
        let take = chunk_len.min(rows.len());
        parts.push(rows.drain(..take).collect::<Vec<_>>());
    }
    let mode = collation_mode();
    // Propagate per-key ORDER BY collations into worker threads (TLS does not
    // cross thread boundaries).
    let order_modes: Vec<CollateMode> = crate::sortexec::sort::order_collations_snapshot();
    let order_json: Vec<bool> = crate::sortexec::sort::order_json_keys_snapshot();
    let mut handles = Vec::with_capacity(parts.len());
    for mut part in parts {
        let by = by.to_vec();
        let schema = schema.to_vec();
        let order_modes = order_modes.clone();
        let order_json = order_json.clone();
        handles.push(thread::spawn(move || {
            with_collation(mode, || {
                with_order_specs(order_modes, order_json, || {
                    part.sort_by(|a, b| compare_rows(a, b, &by, &schema));
                    part
                })
            })
        }));
    }
    let mut sorted = Vec::with_capacity(handles.len());
    for handle in handles {
        sorted.push(
            handle
                .join()
                .map_err(|_| Error::new(ERR_UNKNOWN_ERROR, "parallel sort worker panicked"))?,
        );
    }
    *rows = merge_sorted_parts(sorted, by, schema);
    Ok(())
}

/// Go `slices.SortFunc` (pdqsort) port. TiDB sorts each worker's batch with
/// Go's pdqsort, whose swap sequence determines the order of tied keys.
fn go_pdqsort<T, F>(data: &mut [T], cmp: F)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    let n = data.len();
    if n <= 1 {
        return;
    }
    let limit = usize::BITS - n.leading_zeros();
    pdqsort_cmp(data, 0, n, limit as i32, cmp);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortedHint {
    Unknown,
    Increasing,
    Decreasing,
}

fn pdqsort_cmp<T, F>(
    data: &mut [T],
    mut a: usize,
    mut b: usize,
    mut limit: i32,
    cmp: F,
) where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    const MAX_INSERTION: usize = 12;
    let mut was_balanced = true;
    let mut was_partitioned = true;
    loop {
        let length = b - a;
        if length <= MAX_INSERTION {
            insertion_sort_cmp(data, a, b, cmp);
            return;
        }
        if limit == 0 {
            heap_sort_cmp(data, a, b, cmp);
            return;
        }
        if !was_balanced {
            break_patterns_cmp(data, a, b);
            limit -= 1;
        }
        let (mut pivot, mut hint) = choose_pivot_cmp(data, a, b, cmp);
        if hint == SortedHint::Decreasing {
            reverse_range_cmp(data, a, b);
            pivot = (b - 1) - (pivot - a);
            hint = SortedHint::Increasing;
        }
        if was_balanced && was_partitioned && hint == SortedHint::Increasing {
            if partial_insertion_sort_cmp(data, a, b, cmp) {
                return;
            }
        }
        if a > 0 && !cmp(&data[a - 1], &data[pivot]).is_lt() {
            let mid = partition_equal_cmp(data, a, b, pivot, cmp);
            a = mid;
            continue;
        }
        let (mid, already_partitioned) = partition_cmp(data, a, b, pivot, cmp);
        was_partitioned = already_partitioned;
        let left_len = mid - a;
        let right_len = b - mid;
        let balance_threshold = length / 8;
        if left_len < right_len {
            was_balanced = left_len >= balance_threshold;
            pdqsort_cmp(data, a, mid, limit, cmp);
            a = mid + 1;
        } else {
            was_balanced = right_len >= balance_threshold;
            pdqsort_cmp(data, mid + 1, b, limit, cmp);
            b = mid;
        }
    }
}

fn insertion_sort_cmp<T, F>(data: &mut [T], a: usize, b: usize, cmp: F)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    for i in a + 1..b {
        let mut j = i;
        while j > a && cmp(&data[j], &data[j - 1]).is_lt() {
            data.swap(j, j - 1);
            j -= 1;
        }
    }
}

fn sift_down_cmp<T, F>(data: &mut [T], lo: usize, hi: usize, first: usize, cmp: F)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    let mut root = lo;
    loop {
        let mut child = 2 * root + 1;
        if child >= hi {
            break;
        }
        if child + 1 < hi && cmp(&data[first + child], &data[first + child + 1]).is_lt() {
            child += 1;
        }
        if !cmp(&data[first + root], &data[first + child]).is_lt() {
            return;
        }
        data.swap(first + root, first + child);
        root = child;
    }
}

fn heap_sort_cmp<T, F>(data: &mut [T], a: usize, b: usize, cmp: F)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    let first = a;
    let lo = 0usize;
    let hi = b - a;
    let mut i = (hi - 1) / 2;
    loop {
        sift_down_cmp(data, i, hi, first, cmp);
        if i == 0 {
            break;
        }
        i -= 1;
    }
    let mut i = hi;
    while i > 0 {
        i -= 1;
        data.swap(first, first + i);
        sift_down_cmp(data, lo, i, first, cmp);
    }
}

fn partition_cmp<T, F>(
    data: &mut [T],
    a: usize,
    b: usize,
    pivot: usize,
    cmp: F,
) -> (usize, bool)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    data.swap(a, pivot);
    let mut i = a + 1;
    let mut j = b - 1;
    while i <= j && cmp(&data[i], &data[a]).is_lt() {
        i += 1;
    }
    while i <= j && !cmp(&data[j], &data[a]).is_lt() {
        j -= 1;
    }
    if i > j {
        data.swap(j, a);
        return (j, true);
    }
    data.swap(i, j);
    i += 1;
    if j == 0 {
        // j can only reach 0 inside the loop below when a > 0; guard anyway.
        data.swap(j, a);
        return (j, false);
    }
    j -= 1;
    loop {
        while i <= j && cmp(&data[i], &data[a]).is_lt() {
            i += 1;
        }
        while i <= j && !cmp(&data[j], &data[a]).is_lt() && j > 0 {
            j -= 1;
        }
        if i > j {
            break;
        }
        data.swap(i, j);
        i += 1;
        if j == 0 {
            break;
        }
        j -= 1;
    }
    data.swap(j, a);
    (j, false)
}

fn partition_equal_cmp<T, F>(data: &mut [T], a: usize, b: usize, pivot: usize, cmp: F) -> usize
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    data.swap(a, pivot);
    let mut i = a + 1;
    let mut j = b - 1;
    loop {
        while i <= j && !cmp(&data[a], &data[i]).is_lt() {
            i += 1;
        }
        while i <= j && cmp(&data[a], &data[j]).is_lt() && j > 0 {
            j -= 1;
        }
        if i > j {
            break;
        }
        data.swap(i, j);
        i += 1;
        if j == 0 {
            break;
        }
        j -= 1;
    }
    i
}

fn partial_insertion_sort_cmp<T, F>(data: &mut [T], a: usize, b: usize, cmp: F) -> bool
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    const MAX_STEPS: usize = 5;
    const SHORTEST_SHIFTING: usize = 50;
    let mut i = a + 1;
    for _ in 0..MAX_STEPS {
        while i < b && !cmp(&data[i], &data[i - 1]).is_lt() {
            i += 1;
        }
        if i == b {
            return true;
        }
        if b - a < SHORTEST_SHIFTING {
            return false;
        }
        data.swap(i, i - 1);
        if i - a >= 2 {
            let mut j = i - 1;
            while j >= 1 {
                if !cmp(&data[j], &data[j - 1]).is_lt() {
                    break;
                }
                data.swap(j, j - 1);
                j -= 1;
            }
        }
        if b - i >= 2 {
            for j in i + 1..b {
                if !cmp(&data[j], &data[j - 1]).is_lt() {
                    break;
                }
                data.swap(j, j - 1);
            }
        }
    }
    false
}

fn break_patterns_cmp<T>(data: &mut [T], a: usize, b: usize) {
    let length = b - a;
    if length >= 8 {
        let mut random = length as u64;
        let modulus = 1usize << (usize::BITS - length.leading_zeros());
        let start = a + (length / 4) * 2 - 1;
        for idx in start..=start + 2 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let mut other = ((random as usize) & (modulus - 1)) as usize;
            if other >= length {
                other -= length;
            }
            data.swap(idx, a + other);
        }
    }
}

fn choose_pivot_cmp<T, F>(data: &mut [T], a: usize, b: usize, cmp: F) -> (usize, SortedHint)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    const SHORTEST_NINTHER: usize = 50;
    const MAX_SWAPS: usize = 4 * 3;
    let l = b - a;
    let mut swaps = 0usize;
    let mut i = a + l / 4;
    let mut j = a + l / 4 * 2;
    let mut k = a + l / 4 * 3;
    if l >= 8 {
        if l >= SHORTEST_NINTHER {
            i = median_adjacent_cmp(data, i, &mut swaps, cmp);
            j = median_adjacent_cmp(data, j, &mut swaps, cmp);
            k = median_adjacent_cmp(data, k, &mut swaps, cmp);
        }
        j = median_cmp(data, i, j, k, &mut swaps, cmp);
    }
    let hint = if swaps == 0 {
        SortedHint::Increasing
    } else if swaps == MAX_SWAPS {
        SortedHint::Decreasing
    } else {
        SortedHint::Unknown
    };
    (j, hint)
}

fn order2_cmp<T, F>(
    data: &[T],
    a: usize,
    b: usize,
    swaps: &mut usize,
    cmp: F,
) -> (usize, usize)
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    if cmp(&data[b], &data[a]).is_lt() {
        *swaps += 1;
        return (b, a);
    }
    (a, b)
}

fn median_cmp<T, F>(
    data: &[T],
    a: usize,
    b: usize,
    c: usize,
    swaps: &mut usize,
    cmp: F,
) -> usize
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    let (a, b) = order2_cmp(data, a, b, swaps, cmp);
    let (b, c) = order2_cmp(data, b, c, swaps, cmp);
    let (a, b) = order2_cmp(data, a, b, swaps, cmp);
    let _ = c;
    b
}

fn median_adjacent_cmp<T, F>(
    data: &[T],
    a: usize,
    swaps: &mut usize,
    cmp: F,
) -> usize
where
    F: Fn(&T, &T) -> std::cmp::Ordering + Copy,
{
    median_cmp(data, a - 1, a, a + 1, swaps, cmp)
}

fn reverse_range_cmp<T>(data: &mut [T], a: usize, b: usize) {
    let mut i = a;
    let mut j = b - 1;
    while i < j {
        data.swap(i, j);
        i += 1;
        j -= 1;
    }
}

fn merge_sorted_parts(
    parts: Vec<Vec<Vec<Datum>>>,
    by: &[ByItem],
    schema: &[String],
) -> Vec<Vec<Datum>> {
    let mut iters: Vec<_> = parts.into_iter().map(|part| part.into_iter()).collect();
    let mut heads: Vec<Option<Vec<Datum>>> = iters.iter_mut().map(|it| it.next()).collect();
    let mut out = Vec::new();
    loop {
        let mut best: Option<usize> = None;
        for (i, head) in heads.iter().enumerate() {
            let Some(row) = head else {
                continue;
            };
            match best {
                None => best = Some(i),
                Some(cur) => {
                    if compare_rows(
                        row,
                        heads[cur]
                            .as_ref()
                            .expect("best index still has a head row"),
                        by,
                        schema,
                    )
                    .is_lt()
                    {
                        best = Some(i);
                    }
                }
            }
        }
        let Some(i) = best else {
            break;
        };
        out.push(heads[i].take().expect("best head row"));
        heads[i] = iters[i].next();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode};

    fn by_id() -> Vec<ByItem> {
        vec![ByItem {
            expr: ExprNode::Column(ColumnNameExpr {
                schema: None,
                table: None,
                name: "id".to_string(),
            }),
            desc: false,
            reorder: false,
        }]
    }

    #[test]
    fn test_parallel_sort_matches_serial() {
        let schema = vec!["id".to_string(), "name".to_string()];
        let rows = vec![
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(4), Datum::Bytes(b"d".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(0), Datum::Bytes(b"z".to_vec())],
        ];
        let mut serial = rows.clone();
        parallel_sort_rows_with(&mut serial, &by_id(), &schema, 1).unwrap();
        let mut parallel = rows;
        parallel_sort_rows_with(&mut parallel, &by_id(), &schema, 3).unwrap();
        assert_eq!(serial, parallel);
        assert_eq!(serial[0][0], Datum::I64(0));
        assert_eq!(serial[4][0], Datum::I64(4));
    }
}
