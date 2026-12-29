# 包级审计结论：pkg/table

- **包/层级**：T1 · `pkg/table`（1 文件 / 1 行：`lib.rs` 仅 `#![forbid(unsafe_code)]`）
- **包级结论**：`missing-deferred`（空壳包）
- **对照**：TiDB `pkg/table/{table,tables,codec,partition,context,filter}.go` 约 9,578 行（Table 接口、TableFromMeta、分区迭代器、`Row` 编解码等）。
- **关键事实（E1）**：
  - `pkg/table/lib.rs` 仅一行 crate 属性，无任何结构体/函数/导出符号。
  - 对应职责分散：行编解码在 `pkg/tablecodec`（2 文件 438 行，见 `cards/tablecodec/README.md`）；表元数据/分区在 `pkg/meta/model`（见 `cards/meta/meta.md` 与 AU-032）；执行器直接消费 `sealdb_meta::TableInfo` + `sealdb_tablecodec`。
- **影响**：D1/D12 文件映射缺失；T1 包级入口空壳，调用链无法按 TiDB 层级对应（属于“壳文件”）。
- **修复建议**：若需要 API 对齐可建立 `Table` trait 包并收拢 `TableCodec`/分区访问；否则在范围说明中标记为合并到 `tablecodec`/`meta` 的有意省略。
- **关联账本**：AU-032（分区模型层）、`cards/tablecodec/README.md`。
- **审核记录**：2026-12-29 读全包源码，建卡。
