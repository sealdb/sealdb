# `pkg/meta` 包级结论

- **状态**：`simplified`（模型层真实，持久化为单 blob 简化链路）。
- **S 级**：`meta.rs` S1（+Domain 单 blob 持久化 S2）；`model/partition.rs` S1。
- **主要发现**：AU-020（元数据全量落盘/同步）、AU-032（分区裁剪逻辑内置于 model 层、JSON 模型、嵌套子分区缺失）。
- **卡片**：[meta.md](meta.md)
