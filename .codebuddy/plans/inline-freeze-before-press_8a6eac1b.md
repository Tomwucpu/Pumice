---
name: inline-freeze-before-press
overview: 把行内展开的冻结时机从「按下后新位置」改为「按下前的显示状态」：鼠标按下时界面保持不变，松开后才按新选区首尾字符收敛。
todos:
  - id: press-snapshot-helpers
    content: 在 editor.rs 新增 frozen_at_press、drag_frozen 覆盖 Pressed、revealed_inline_at 冻结优先并同步注释
    status: completed
  - id: mouse-down-wiring
    content: on_mouse_down 顶部快照按下前展开态并删除按下后的旧快照块
    status: completed
    dependencies:
      - press-snapshot-helpers
  - id: tests-update
    content: 改写 drag_frozen 与冻结优先断言，新增 frozen_at_press 用例 [skill:test-driven-development]
    status: completed
    dependencies:
      - mouse-down-wiring
  - id: verify-and-docs
    content: 跑定向测试并同步 architecture.md、requirements.md [skill:targeted-testing][skill:doc-sync][skill:verification-before-completion]
    status: completed
    dependencies:
      - tests-update
---

## 需求概述
调整 Markdown 实时编辑器中行内样式（粗体、斜体、链接等）定界符的展开时机：鼠标按下时不再立刻改变展开状态，只有松开鼠标、选区确定后才按选区首尾重新展开。

## 核心功能
- **按下即冻结**：鼠标按下瞬间保持"按下之前"的展开状态不变，界面不重排；若按下位置本身没有展开内联，则先不展开。
- **拖动期间不变**：拖选过程中选区末端移动不改变展开集合，定界符不再反复弹出/收回。
- **松开才收敛**：松开鼠标后丢弃冻结，按最终选区的首个字符与末个字符是否落在行内样式内决定展开，此时才"跳"到按下位置。
- **单击同样延后**：按下后未拖动直接松开（空选区）也遵循"按下不变、松开才展开"。
- **保留既有规则**：松开后空选区仍按"光标在样式内部或正好在样式末尾都展开"处理；非空选区只检查首尾字符，被完整包住但不接触首尾的样式保持收起。

## 视觉与交互效果
按下鼠标的瞬间画面完全静止，不会出现定界符闪现或整行文字宽度跳动；拖动选区时画面同样稳定；松开鼠标后才一次性把展开态定位到新选区首尾，视觉上只有一次收敛而非两次抖动。


## 技术栈
沿用现有实现，不引入依赖：Rust + GPUI（`crates/desktop`）、`pumice-core` 的 `Markdown` 查询、`Document` 字符边界工具、Rust 内置 `#[test]`。

## 实现方案
当前问题定位：`crates/desktop/src/editor.rs:2266` 的 `on_mouse_down` 监听器先把选区移到按下点（2324-2330），**再**按新位置快照冻结集合（2332-2341），因此按下瞬间就按新位置展开，导致重排。

改为「按下前快照」：

1. **新增纯函数 `frozen_at_press`**（置于 `revealed_inline_at` 附近，211-249 行区块内）：
   - 入参 `syntax: &Markdown`、`doc: &Document`、`selection: Selection`（按下前的选区）、`sticky: Option<&Range<usize>>`（按下前的 `expanded_inline`）。
   - 输出 `revealed_inline_at(syntax, doc, selection, None)`，若 `sticky` 被 `inline_owner_revealed` 命中且不在集合内则追加。
   - 理由：把"按下前正在展开的行内样式"（含格式命令后残留的粘性 owner）原样保留，界面零变化；纯函数便于单测。
2. **`on_mouse_down` 顶部立即赋值**：在 `this.editor.expanded_inline = None;`（2273）之前、任何选区改动之前计算并写入 `this.editor.frozen_inline`，随后删除 2332-2341 处的旧快照块。
   - 组合态（`this.editor.composition.is_some()`）或 `view_syntax()` 返回 `None`（解析落后）时置 `None`：`view()` 返回的是 `ime.view` overlay 文档，`clear_composition`（2134-2145）会直接丢弃该 overlay，偏移必然失效，此时回退实时计算。
   - 顶部赋值后若 `commit_lang_edit` / `replace_with` 产生编辑，现有逻辑会把 `frozen_inline` 清空（`replace_with` 约 818 行），这正是期望行为；因此**不要**在函数尾部再赋值一次，否则会把清除结果覆盖回陈旧快照。
   - `Ctrl+点击链接/脚注` 的提前 `return` 分支会留下已赋值但 `text_drag` 仍为 `Idle` 的快照，`drag_frozen` 返回 `None`，无可见影响，下次按下即覆盖。
3. **`drag_frozen` 扩大到 `Pressed`**（203-209）：`Idle → None`，`Pressed(_) | Selecting → frozen`。单击（按下即松开）因此也满足"按下不展开、松开才展开"。
4. **`revealed_inline_at` 恢复"冻结优先"**（211-229）：把 `if let Some(frozen)` 放回 `range.is_empty()` 之前。
   - 原因：按下后选区是空选区（`Selection::caret(P)`），若空选区分支优先，则冻结被绕过，按下仍会立即重排，正好是本次要修的问题。
   - 代价：拖选拖回起点时显示仍是按下前状态，松开后收敛；可接受。
5. **注释同步**：`Editor::frozen_inline` 字段注释（281）、`TextDrag::selecting` 注释（197）、`drag_frozen` 注释（203）、`render_segment` 揭示规则第 3 条（2601）。
6. **文档同步**：`docs/architecture.md:145` 中"拖选期间冻结按下瞬间的展开快照（`Editor::frozen_inline`，仅 `TextDrag::Selecting` 生效）"改为"按下鼠标即冻结按下前的展开态（`Editor::frozen_inline`，`Pressed`/`Selecting` 均生效），松开后才按首尾字符收敛"；`docs/requirements.md` 对应条目同步。

## 实施要点
- **不改动**：`render_segment` 的输入法组合分支（2608-2609）、标题前缀揭示分支（2616-2625）、`expanded_inline` 判定（2626-2631）、`editor.rs` 的 mark 隐藏过滤。标题前缀属于块级揭示路径，本次不纳入"按下不重排"范围（如需后续处理，可在该分支加 `frozen.is_none()` 守卫）。
- **性能**：快照只在按下时计算一次（两次二分 + 小 Vec），拖选期间每行仅 `frozen.to_vec()`，与现状同阶。
- **状态生命周期**：`frozen_inline` 的清理点保持现有全集（`on_mouse_up`/`on_mouse_up_out`/`on_mouse_move` 的 `pressed_button` 兜底/`replace_with`/`select_all_smart`/`place_caret`/`load`），本次只改变写入时机与读取条件。
- **测试同步**：`drag_frozen_only_applies_while_selecting`（5271）与 `revealed_inline_at_uses_selection_ends_and_freezes_on_drag` 中"拖回起点时冻结失效"的断言（5244-5249）与新语义冲突，需按"冻结优先"改写。

## 目录结构

```
Pumice/
├── crates/desktop/src/editor.rs   # [MODIFY] 新增 frozen_at_press；drag_frozen 覆盖 Pressed；
│                                  #   revealed_inline_at 冻结优先；on_mouse_down 顶部快照并删除
│                                  #   旧快照块；同步字段/函数/render_segment 注释；改写与新增单测
└── docs/
    ├── architecture.md            # [MODIFY] 145 行揭示规则中的冻结时机描述
    └── requirements.md            # [MODIFY] 展开与聚焦态验收条目中的冻结时机描述
```

## 关键代码结构

```rust
// crates/desktop/src/editor.rs
/// 鼠标按下瞬间要冻结的展开集合：保持按下前的显示不变（含粘性 owner）。
fn frozen_at_press(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    sticky: Option<&Range<usize>>,
) -> Vec<Range<usize>>;

/// 非 `Idle` 状态（按下或拖选）都使用冻结快照；松开后回到实时计算。
fn drag_frozen<'a>(
    text_drag: &TextDrag,
    frozen: Option<&'a [Range<usize>]>,
) -> Option<&'a [Range<usize>]>;
```


## Agent Extensions
### Skill
- **test-driven-development**
  - Purpose: 先改写/新增失败用例（`drag_frozen` 覆盖 `Pressed`、`revealed_inline_at` 冻结优先、`frozen_at_press` 保持按下前展开态），再实现，确保"按下不重排、松开才收敛"被行为断言锁定。
  - Expected outcome: 新增用例先红后绿，且 `cargo test -p pumice` 除既有无关失败外全绿。
- **targeted-testing**
  - Purpose: 只跑受影响范围（`cargo test -p pumice editor::tests`、`cargo test -p pumice-core`），避免不必要的全量编译等待。
  - Expected outcome: 得到最小充分测试集与通过证据。
- **doc-sync**
  - Purpose: 代码验证通过后同步 `docs/architecture.md` 与 `docs/requirements.md` 中的冻结时机描述，避免文档与实现冲突。
  - Expected outcome: 两处文档与新的 `Pressed`/`Selecting` 语义一致，无残留"仅 Selecting 生效"表述。
- **verification-before-completion**
  - Purpose: 声称完成前核对编译、定向测试输出与改动清单。
  - Expected outcome: 有证据的完成结论。
