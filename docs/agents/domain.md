# Domain 文档

本文档规定 engineering skills 在探索代码库时，应如何读取和使用本仓库的领域文档。

## 探索代码前需要读取

- 仓库根目录的 **`CONTEXT.md`**；或者
- 如果仓库根目录存在 **`CONTEXT-MAP.md`**，则按照其中的映射读取与当前任务相关的各个 `CONTEXT.md`。
- **`docs/adr/`** 中与当前工作区域有关的 ADR。在 multi-context 仓库中，还应检查 `src/<context>/docs/adr/` 下的 context 级决策。

如果上述文件不存在，应当静默继续，不要报告文件缺失，也不要预先建议创建。`/domain-modeling` skill 会在术语或架构决策真正得到确认时按需创建这些文件；该 skill 可由 `/grill-with-docs` 和 `/improve-codebase-architecture` 触发。

## 文件结构

Single-context 仓库（适用于绝大多数仓库）：

```text
/
├── CONTEXT.md
├── docs/adr/
│   ├── 0001-event-sourced-orders.md
│   └── 0002-postgres-for-write-model.md
└── src/
```

Multi-context 仓库（仓库根目录存在 `CONTEXT-MAP.md`）：

```text
/
├── CONTEXT-MAP.md
├── docs/adr/                          ← 系统级决策
└── src/
    ├── ordering/
    │   ├── CONTEXT.md
    │   └── docs/adr/                  ← context 级决策
    └── billing/
        ├── CONTEXT.md
        └── docs/adr/
```

## 使用领域词汇表中的术语

当输出内容需要命名某个领域概念时，例如 Issue 标题、重构建议、假设或测试名称，应使用 `CONTEXT.md` 中定义的术语，不要改用词汇表明确排除的同义词。

如果词汇表中不存在所需概念，通常说明以下两种情况之一：

- 正在引入项目并未使用的新语言，应重新考虑；
- 领域模型确实存在缺口，应记录并交由 `/domain-modeling` 处理。

## 明确指出与 ADR 的冲突

如果输出内容与现有 ADR 冲突，应明确说明冲突，而不能静默覆盖：

> _与 ADR-0007（event-sourced orders）冲突，但值得重新讨论，因为……_
