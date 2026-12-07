/// 首次启动展示的示例文档，内容与 `docs/design/prototype.html` 中的样例一致，
/// 用来让排版、代码块、表格与任务列表一眼可见。文档保持“未修改”状态。
pub const SAMPLE: &str = r#"# 增量解析的实现

2026 年 12 月 7 日 · 工程笔记

把一份 Markdown 文档从按键到看见结果压进 50 毫秒以内，是 Pumice 全部工程决策的起点。为此我们放弃了现成的富文本控件，直接从源文出发，让排版成为一次可预测的函数调用，而不是一堆状态之间的协商。

> 解析结果必须与修订号同源。视觉可以滞后，坐标不能。

## 为什么不用富文本视图

WebView 方案能在两小时内做出可用的原型，代价是把文本模型的解释权交给浏览器。选区映射、输入法、撤销栈都必须穿过一层不透明的 DOM，任何一处错位都只能靠补丁掩盖。

- 每个按键都要经过一次跨进程往返，组合输入尤其明显
- 拼音预编辑无法与文档模型同源，候选框位置只能估
- 1 MiB 文档的样式重算时机不可预期

## 增量解析的代价

Rope 让插入的复杂度稳定在 `O(log n)`，但排版仍需要知道这一段属于哪个元素。我们的做法是合并 30 毫秒内的编辑请求，只解析最新快照，再用同一版源文核验标记区间。

```rust
// 合并窗口内只解析最新快照，过期结果直接丢弃
fn converge(&mut self, revision: u64, snapshot: &Snapshot) -> bool {
    if snapshot.revision() != revision {
        return false;
    }
    let parsed = markdown::parse(snapshot);
    self.publish(parsed);
    true
}
```

解析结果只有在修订号匹配时才允许发布。慢一拍的排版不会污染光标位置，这是整个模型里最容易被忽视的一条不变式：**视觉可以滞后，坐标不能。**

| 策略 | 传输体积 | 首帧延迟 |
| --- | --- | --- |
| 全量重排 | 12.4 MB/s | 48 ms |
| 增量合并 | 1.8 MB/s | 11 ms |
| 视口优先 | 0.9 MB/s | 6 ms |

视口优先把全量重排拆成两段：先保证可见行正确，再在空闲时补齐其余。上表是同一份 1 MiB 样本的三次采样。

## 排版收敛

### 输入路径

键盘事件进入核心层后，只做三件事：定位字节区间、提交编辑事务、标记需要重绘的行。其余全部异步。

- [x] 固定 GPUI 0.2.2 并锁定版本
- [x] 打通 Rope 字节与 UTF-16 的映射
- [ ] 微软拼音候选框跟随光标
- [ ] 在基准机上采集 p95 数据

### 取消与回退

撤销记录保存变更前后的文本与选区，而不是按键序列。这意味着一次粘贴、一次表格行交换、一次图片路径改写，都可以作为**一个**原子操作回退。旧的 ~~按操作重放~~ 方案在表格上会拆成十几次撤销，已经废弃。

## 还差什么

公式、Mermaid、多标签和导出都还没有排进首版。目前唯一必须达标的事情是：在 16 GiB、SSD 的机器上，冷启动到可编辑帧不超过一秒，静置内存不超过 80 MiB。其余优化都建立在这条线之上。

---

下一步是在基准机上补齐 p95 采样，并验证微软拼音的候选框位置。
"#;

#[cfg(test)]
mod tests {
    use super::SAMPLE;

    #[test]
    fn sample_exercises_every_block_kind() {
        let parsed = pumice_core::Markdown::parse(SAMPLE);
        assert!(
            parsed
                .code_blocks
                .iter()
                .any(|block| block.language.as_deref() == Some("rust")),
            "示例需要带语言的代码块"
        );
        assert!(!parsed.quotes.is_empty(), "示例需要引用块");
        assert!(!parsed.tables.is_empty(), "示例需要表格");
        assert!(parsed.tasks.len() >= 4, "示例需要任务列表");
        assert!(parsed.headings.len() >= 5, "示例需要多级标题");
        assert!(parsed.pictures.is_empty());
    }
}
