---
name: inline-reveal-selection
overview: 修正 Markdown 编辑器拖选内容时行内样式（inline）末尾一直展开的问题：拖选期间冻结展开集合，选区完成后按「选区首字符与末字符」是否属于行内样式决定展开，同时修正 expanded_inline 的闭区间判断。
todos:
  - id: core-inline-semantics
    content: 在 markdown.rs 抽出半开查询并新增 inline_revealed_between，保留 inline_owners_at 闭区间
    status: completed
  - id: core-tests
    content: 更新 render_alignment 选区端点断言并新增末尾不误展开、中间不展开用例 [skill:test-driven-development]
    status: completed
    dependencies:
      - core-inline-semantics
  - id: editor-reveal-wiring
    content: editor.rs 新增 revealed_inline_at 按选区首尾字符计算并对齐 expanded_inline 判断
    status: completed
    dependencies:
      - core-inline-semantics
  - id: drag-freeze
    content: editor.rs 增加 frozen_inline 字段、Selecting 门控与 mouse_up 清除重绘
    status: completed
    dependencies:
      - editor-reveal-wiring
  - id: desktop-tests-verify
    content: 补 desktop 渲染与冻结用例并跑定向测试验证 [skill:targeted-testing]
    status: completed
    dependencies:
      - core-tests
      - drag-freeze
---

## 用户需求

修复 Markdown 编辑器（Pumice）拖选内容时，选区末尾光标位置的行内样式（粗体、斜体、链接等）一直保持展开的问题。

## 核心功能

- **拖选期间冻结**：按下鼠标时记录当时的行内展开集合，拖拽过程中选区末端移动不再改变展开状态，避免行内定界符反复展开/收起导致文字宽度跳动、鼠标下的字符漂移。
- **选区完成后按首尾判定**：松开鼠标（或非拖拽方式产生的选区）后，检查选区**最前字符**与**最后字符**是否落在行内样式内，命中则展开该样式及其嵌套层。
- **末尾不再误展开**：选区末端紧贴某个行内样式之后（如选中 `x**bold**y` 中的 `x`）时，该样式不再被展开；仅当选区最后一个字符本身属于该样式时才展开。
- **中间样式保持收起**：选区完整包含但不接触首尾的行内样式（如选中整行 `aaa **bbb** ccc`）保持隐藏。
- **单光标行为不变**：空选区（光标）仍沿用「光标在样式内部或正好在样式末尾都展开」的既有规则，保证停在粗体末尾继续输入时定界符可见。
- **非拖拽选区不冻结**：Shift+方向键、双击选词、Ctrl+A 等直接按首尾字符规则实时计算。

## 视觉与交互效果

拖选文字时界面稳定，不再出现行内定界符随鼠标移动不断弹出/收回造成的抖动；松开鼠标后，只有选区首尾真正落在样式内的行内标记展开，其余保持隐藏。


## 技术栈

沿用现有项目栈，不引入新依赖：

- Rust（Cargo workspace），`gpui = 0.2.2` 原生 UI
- `crates/core`：Markdown 解析与语法查询（`pulldown-cmark` + 自建索引）
- `crates/desktop`：渲染、选区与交互
- 测试：Rust 内置 `#[test]`，`cargo test --workspace`

## 实现方案

行内样式「是否展开」目前是每帧从 `selection` 纯函数重算的（`crates/desktop/src/editor.rs:2518-2520` 调用 `inline_revealed_at(anchor, head)`），而 `crates/core/src/markdown.rs:1244` 的 `inline_owners_at` 使用闭区间 `inclusive_end = true`，导致拖选结束时 `head == span.end` 也被判为「在样式内」。改动分三层：

1. **核心查询层（语义拆分）**：保留 `inline_owners_at` 的闭区间行为（单光标语义，已有测试锁定），新增半开查询 `inline_owners_inside(offset)`；把 `inline_revealed_at(anchor, head)` 替换为 `inline_revealed_between(first, last)`，由调用方传入「选区首字符起点」与「末字符起点」，内部对两处做半开命中后取并集。这样核心层不需要知道文本内容，字符边界回退交给持有 `Document` 的渲染层（`Document::grapheme(offset, false)`，`document.rs:152`）。

2. **渲染接线层**：`editor_row` 中的 `revealed` 计算改为「空选区 → `inline_owners_at(head)`；非空选区 → 先求 `first = range.start`、`last = doc.grapheme(range.end, false)`，再 `inline_revealed_between(first, last)`」。抽成纯函数 `revealed_inline_at(syntax, doc, selection, frozen)` 便于单测。同时把 `editor.rs:2532-2538` 的 `expanded_inline` 判断（`owner.start..=owner.end` 闭区间）对齐到同一语义。

3. **拖选冻结层**：`Editor` 新增 `frozen_inline: Option<Vec<Span>>`，在 `on_mouse_down`（`editor.rs:2262-2271`，光标归一化之后）用当前 `head` 的展开集合快照；仅在 `TextDrag::Selecting`（即确实发生拖拽）时使用该快照；`on_mouse_up` / `on_mouse_up_out`（`editor.rs:2290-2297`）清空并 `cx.notify()` 触发重绘，使松开瞬间按新规则收敛。

关键决策与理由：

- **不修改 `inline_owners_at` 的闭区间语义**：`crates/core/tests/render_alignment.rs:622`、`crates/desktop/src/editor.rs:5091/5098` 明确依赖「光标在 `span.end` 也展开」，改动会破坏输入手感与既有测试。
- **末字符用半开命中而非 `end - 1` 字节偏移**：`last = doc.grapheme(range.end, false)` 返回上一个字符边界，再以 `span.start <= last < span.end` 判定，天然避免多字节字符截断；`last` 与 `first` 相等时只查一次。
- **冻结只在 `Selecting` 生效**：`TextDrag::Pressed` 阶段选区仍是单光标（或 Shift+点击的既有选区），此时按实时规则渲染更符合预期；`should_extend` 返回真后才切换为冻结快照，语义与「拖选期间保持」严格一致。
- **`expanded_inline` 同步对齐**：格式命令后残留的 owner 若仍用闭区间，会在「加粗后拖选到粗体外」时继续展开，覆盖掉新规则。

性能：`inline_owners_inside` 复用现有 `partition_point` 索引（`markdown.rs:283`），复杂度 `O(log n + k)`，与现路径一致；每行每帧新增一次 `Document::grapheme` 调用为常数开销；冻结快照让拖拽期间跳过查询，仅做小 `Vec` 复制（通常不超过 4 个区间）。

## 关键代码结构

```rust
// crates/core/src/markdown.rs
impl Markdown {
    /// 光标语义（闭区间，含 `span.end`）：保持不变。
    pub fn inline_owners_at(&self, offset: usize) -> Vec<Span>;

    /// 半开命中：仅当 `span.start <= offset < span.end` 时返回该行内元素及其级联内层。
    pub fn inline_owners_inside(&self, offset: usize) -> Vec<Span>;

    /// 非空选区的揭示集合：`first` 为选区首个字符起点，`last` 为末个字符起点
    /// （由调用方用 `Document::grapheme(end, false)` 求出），两处半开命中的并集。
    pub fn inline_revealed_between(&self, first: usize, last: usize) -> Vec<Span>;
}
```

```rust
// crates/desktop/src/editor.rs
/// 行内展开集合：空选区走光标闭区间规则；非空选区按首尾字符；
/// `frozen` 仅在拖选（`TextDrag::Selecting`）时传入，用于冻结展开态。
fn revealed_inline_at(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    frozen: Option<&[Span]>,
) -> Vec<Span>;
```

## 目录结构

```
Pumice/
├── crates/
│   ├── core/
│   │   ├── src/
│   │   │   └── markdown.rs                 # [MODIFY] 把 inline_owners_at 的查询主体抽成
│   │   │                                   #  私有 inline_owners_with(offset, inclusive_end)，
│   │   │                                   #  新增 inline_owners_inside（半开），
│   │   │                                   #  用 inline_revealed_between(first, last) 替换
│   │   │                                   #  inline_revealed_at(anchor, head)；保留级联展开
│   │   │                                   #  （1248-1286）与排序（1287）逻辑，确保嵌套
│   │   │                                   #  样式、链接、高亮仍整体展开。
│   │   └── tests/
│   │       └── render_alignment.rs         # [MODIFY] 更新 inline_reveal_includes_end_boundary_
│   │                                       #  and_selection_endpoints（626-631 的选区端点断言
│   │                                       #  改为新 API 与半开语义）；新增「选区末尾紧贴粗体
│   │                                       #  不展开」「中间样式不展开」「选中整段含定界符
│   │                                       #  仍展开」用例；保留 622-623 的闭区间断言。
│   └── desktop/
│       └── src/
│           └── editor.rs                   # [MODIFY] 新增 Editor::frozen_inline 字段并在
│                                           #  load(303-304) 清空；TextDrag 增加 selecting()
│                                           #  判定；on_mouse_down(2262-2271) 记录快照；
│                                           #  on_mouse_up/on_mouse_up_out(2290-2297) 清空并
│                                           #  cx.notify()；新增纯函数 revealed_inline_at 供
│                                           #  editor_row(2505-2521) 调用并更新注释；
│                                           #  对齐 expanded_inline 判断(2532-2538)；
│                                           #  补充/更新 5075-5102 的渲染测试。
```

## 实施要点

- **不得改动**：`editor.rs:2515-2516` 的输入法组合分支（固定用组合起点）、`2522-2531` 的标题前缀揭示分支（受 `selection_range.is_empty()` 保护）、`3450-3463` 的 mark 隐藏过滤逻辑。
- **边界情况**：跨行选区（如 `**第一行\n第二行**`）首尾字符分处两行，仍按两处并集处理；`range.end` 回退结果为 0 或小于 `first` 时回退为 `first`，避免空查询。
- **重绘保证**：`on_mouse_up` 目前无 `cx.notify()`，新增清空逻辑后必须补上，否则冻结态会残留到下一次无关重绘。
- **测试同步**：`render_alignment.rs:626-628` 的 `sel_ends` 断言（要求选区起点在 `bold_end` 时粗体仍展开）与本次需求直接冲突，按新语义改为「粗体不展开、斜体展开」；`editor.rs:5079` 的 `inline_revealed_at` 调用改为新 API。
- **影响面控制**：仅改动展开判定链，不动编辑计划、文档模型、块级标记隐藏与图片逻辑。


## Agent Extensions

### Skill
- **test-driven-development**
  - Purpose: 在修改核心语义前先写/改失败用例（`crates/core/tests/render_alignment.rs`），再实现 `inline_owners_inside` 与 `inline_revealed_between`，确保半开语义与闭区间光标语义同时被覆盖。
  - Expected outcome: 新增用例先红后绿，明确锁定「选区末尾紧贴样式不展开、选中样式内仍展开、中间样式不展开」三条行为。

- **targeted-testing**
  - Purpose: 改动后按影响面收敛测试范围，先跑 `cargo test -p pumice_core` 与 `cargo test -p pumice_desktop`，仅在必要时升级全量。
  - Expected outcome: 得到最小充分测试集与通过结论，避免无谓的全量编译等待。

- **verification-before-completion**
  - Purpose: 在声称完成前核对编译、测试输出与改动清单，确认既有闭区间测试（`render_alignment.rs:622`、`editor.rs:5084-5102`）仍通过。
  - Expected outcome: 有证据的完成结论，无回归遗漏。

### SubAgent
- **code-reviewer**
  - Purpose: 对最终 diff 做一次聚焦评审，检查冻结状态生命周期（是否可能残留）、`expanded_inline` 语义一致性、是否误改块级揭示路径。
  - Expected outcome: 输出具体问题清单与修复建议，确认无遗漏分支。
