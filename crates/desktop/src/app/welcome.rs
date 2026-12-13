/// 首次启动展示的示例文档，内容与 `docs/design/prototype.html` 中的样例一致，
/// 用来让排版、代码块、表格与任务列表一眼可见。文档保持“未修改”状态。
pub const SAMPLE: &str = r#"---
title: Typora 1.14.9 全功能 Markdown 渲染测试文档
author: Gemini
date: 2026-12-10
tags: [Markdown, Typora, 功能测试, 语法大全]
---

[TOC]

# 1. 标题与目录测试 (Headings & TOC)

上方的 `[TOC]` 会自动提取本文档的所有标题并生成交互式目录。Typora 支持 1 到 6 级标题：

## 1.1 二级标题 (H2)

### 1.1.1 三级标题 (H3)

#### 1.1.1.1 四级标题 (H4)

##### 1.1.1.1.1 五级标题 (H5)

###### 1.1.1.1.1.1 六级标题 (H6)

---

# 2. 基础文本与内联样式 (Inline Styles)

在 Typora 中，以下基础与扩展内联样式均需在 **偏好设置 -> Markdown** 中确认已勾选对应选项（部分为默认开启，部分如高亮、下标等需手动开启）：

* **加粗文本 (Bold)** 或 __双下划线加粗__
* *斜体文本 (Italic)* 或 _单下划线斜体_
* ***粗斜体文本 (Bold & Italic)***
* ~~删除线文本 (Strikethrough)~~
* <u>下划线文本 (HTML Underline)</u>
* ==高亮文本 (Highlight)== *(需在偏好设置中开启)*
* 上标测试：X^2^ + Y^2^ = Z^2^ *(需在偏好设置中开启)*
* 下标测试：H~2~O 与 CO~2~ *(需在偏好设置中开启)*
* 内联代码：`console.log("Hello, Typora 1.14.9!");`
* 键盘按键样式：<kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd>
* 文本颜色与样式（内联 HTML）：<span style="color: #e74c3c; font-weight: bold;">红色加粗警告文字</span>、<mark style="background-color: #a3e4d7;">自定义背景色</mark>

---

# 3. 段落、换行与分割线 (Paragraphs & Breaks)

这是一个普通段落。在 Markdown 中，段落之间通过一个或多个空行分隔。

如果你需要在同一段落内强制换行（Soft Break / Hard Break），可以在行尾添加两个空格后回车，或者使用 `<br>` 标签：<br>这里就是强制换行后的内容。

下面是三种分割线语法的渲染测试（均渲染为水平分割线）：

***

---

___

---

# 4. 引用块与提示框 (Blockquotes & Callouts / Alerts)

## 4.1 基础与嵌套引用

> 这是一级引用块。
> 它可以包含多行内容。
>
> > 这是嵌套的二级引用块。
> >
> > * 引用块内部也可以包含列表
> > * 或者 `内联代码` 与 **加粗文字**。

## 4.2 GitHub 风格警告框 (Alerts / Callouts)

*注：Typora 1.9+ 及 1.14.9 全面支持 GitHub 风格的 Alerts 提示框渲染（需确保主题支持或已开启相关兼容设置）：*

> [!NOTE]
> **Note (提示)**：提供用户即使在快速浏览时也应该注意的有用信息。

> [!TIP]
> **Tip (技巧)**：提供有助于用户更好或更轻松地完成任务的建议。

> [!IMPORTANT]
> **Important (重要)**：用户成功完成任务所必须掌握的关键信息。

> [!WARNING]
> **Warning (警告)**：由于存在潜在风险，需要用户立即关注的紧急内容。

> [!CAUTION]
> **Caution (注意/危险)**：提醒用户某些操作可能带来的负面或破坏性后果。

---

# 5. 列表系统 (Lists)

## 5.1 无序列表 (Unordered Lists)

* 项目一
* 项目二
  * 子项目 2.1
  * 子项目 2.2
    * 三级子项目 2.2.1
* 项目三

## 5.2 有序列表 (Ordered Lists)

1. 第一步：打开 Typora
2. 第二步：导入测试文档
   1. 检查偏好设置
   2. 切换不同主题预览
3. 第三步：导出为 PDF 或 HTML

## 5.3 任务列表 (Task Lists)

- [x] 已完成：基础 Markdown 语法测试
- [x] 已完成：LaTeX 数学公式测试
- [ ] 待完成：检查自定义 CSS 主题兼容性
- [ ] 待完成：测试导出 Word (.docx) 格式效果

---

# 6. 链接、图片与脚注 (Links, Images & Footnotes)

## 6.1 链接与自动网址

* 行内链接：[访问 Typora 官方网站](https://typora.io "Typora 官网")
* 引用式链接：[Typora 支持文档][typora-support]
* 锚点跳转链接：[点击跳回第 1 节：标题与目录测试](#1-标题与目录测试-headings--toc)
* 自动识别 URL：https://support.typora.io/
* 自动识别邮箱：<support@typora.io>

[typora-support]: https://support.typora.io/ "Typora Support"

## 6.2 脚注 (Footnotes)

在学术写作或技术文档中，脚注非常有用[^1]。你也可以添加多段落的复杂脚注[^2]。

[^1]: 这是一个简短的文本脚注，点击右侧箭头可以返回正文。
[^2]: 这是一个包含代码和链接的脚注示例：`npm install` 或访问 [Markdown 指南](https://www.markdownguide.org/)。

## 6.3 图片与缩放控制 (Images)

标准 Markdown 图片语法（使用在线占位图测试）：

![标准图片测试](https://placehold.co/600x150/2c3e50/ffffff?text=Typora+Standard+Image+Test "标准图片悬停提示")

Typora 专属图片缩放属性（通过 `<img>` 标签调整尺寸与对齐）：

<img src="https://placehold.co/400x120/27ae60/ffffff?text=Zoom+50%25+Image" alt="缩放图片" style="zoom:50%;" />

---

# 7. 表格系统 (Tables)

支持左对齐、居中对齐、右对齐，以及单元格内的内联样式：

| 功能模块     |     语法支持度      | 对齐方式测试 (右对齐) | 备注说明             |
| :----------- | :-----------------: | --------------------: | :------------------- |
| **基础排版** |      原生支持       |                  100% | 包含标题、列表、引用 |
| **代码高亮** |     CodeMirror      |                 99.9% | 支持超百种编程语言   |
| **数学公式** |       MathJax       |                  100% | 支持行内与块级公式   |
| **图表绘制** | Mermaid / Flowchart |                 98.5% | 需在偏好设置中开启   |

---

# 8. 代码块与语法高亮 (Code Blocks)

## 8.1 Python 代码测试

```python
import math
from typing import List

def calculate_primes(limit: int) -> List[int]:
    """使用埃拉托斯特尼筛法计算质数"""
    sieve = [True] * (limit + 1)
    for num in range(2, int(math.sqrt(limit)) + 1):
        if sieve[num]:
            for multiple in range(num * num, limit + 1, num):
                sieve[multiple] = False
    return [num for num in range(2, limit + 1) if sieve[num]]

if __name__ == "__main__":
    print(f"50以内的质数: {calculate_primes(50)}")
```

## 8.2 TypeScript / JavaScript 代码测试

```typescript
interface FeatureTest {
  id: number;
  name: string;
  supported: boolean;
}

const typoraFeatures: FeatureTest[] = [
  { id: 1, name: "Live Preview", supported: true },
  { id: 2, name: "Mermaid Diagrams", supported: true }
];

const summary = typoraFeatures
  .filter(f => f.supported)
  .map(f => f.name)
  .join(", ");

console.log(`已支持特性: ${summary}`);
```

## 8.3 Diff 差异对比高亮测试

```diff
- const oldVersion = "1.13.0";
+ const currentVersion = "1.14.9";
  function checkUpdate() {
-     return false;
+     return true;
  }
```

---

# 9. 数学公式测试 (LaTeX / MathJax)

*(请确保在 **偏好设置 -> Markdown -> Markdown 扩展语法** 中勾选了 `内联公式`)*

## 9.1 行内公式 (Inline Math)

质能方程 $E = mc^2$ 是物理学中最著名的公式之一。圆的面积公式为 $A = \pi r^2$，其中 $\pi \approx 3.14159$。

## 9.2 块级公式 (Display Math)

### 微积分与极限

$$
\int_{-\infty}^{\infty} e^{-x^2} \, dx = \sqrt{\pi}
$$

### 麦克斯韦方程组（多行对齐）

$$
\begin{aligned}
\nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\
\nabla \cdot \mathbf{B} &= 0 \\
\nabla \times \mathbf{E} &= -\frac{\partial \mathbf{B}}{\partial t} \\
\nabla \times \mathbf{B} &= \mu_0 \mathbf{J} + \mu_0 \varepsilon_0 \frac{\partial \mathbf{E}}{\partial t}
\end{aligned}
$$

### 矩阵与行列式

$$
\mathbf{A} = \begin{pmatrix}
a_{11} & a_{12} & \cdots & a_{1n} \\
a_{21} & a_{22} & \cdots & a_{2n} \\
\vdots & \vdots & \ddots & \vdots \\
a_{m1} & a_{m2} & \cdots & a_{mn}
\end{pmatrix}
$$

### 化学方程式（mhchem 扩展）

$$
\ce{2H2 + O2 ->[点燃] 2H2O}
$$

---

# 10. 图表渲染测试 (Diagrams)

*(请确保在 **偏好设置 -> Markdown -> 图表** 中勾选了 `图表 (Sequence, Flowchart, Mermaid)`)*

## 10.1 Mermaid 流程图 (Flowchart)

```mermaid
graph TD
    A[开始测试 Typora 1.14.9] --> B{偏好设置是否开启扩展?}
    B -- 是 --> C[完整渲染所有语法]
    B -- 否 --> D[前往 偏好设置 -> Markdown 开启]
    D --> C
    C --> E[导出 PDF / HTML / Word]
    E --> F[测试完成]
```

## 10.2 Mermaid 时序图 (Sequence Diagram)

```mermaid
sequenceDiagram
    autonumber
    actor User as 用户
    participant Editor as Typora 编辑器
    participant Engine as 渲染引擎 (MathJax/Mermaid)

    User->>Editor: 输入 Markdown 源码
    Editor->>Engine: 实时解析 AST 语法树
    Engine-->>Editor: 返回所见即所得 DOM 节点
    Editor-->>User: 无缝展示最终排版效果
```

## 10.3 Mermaid 甘特图 (Gantt Chart)

```mermaid
gantt
    title Typora 功能测试计划表
    dateFormat  YYYY-MM-DD
    section 基础语法
    文本与列表测试       :done,    des1, 2026-12-01, 2d
    表格与链接测试       :done,    des2, after des1, 2d
    section 高级扩展
    LaTeX 数学公式测试   :active,  des3, 2026-12-05, 3d
    Mermaid 图表测试     :         des4, after des3, 2d
```

## 10.4 Mermaid 饼图 (Pie Chart)

```mermaid
pie title 文档内容占比分析
    "文本与排版" : 40
    "代码块" : 25
    "数学公式" : 20
    "图表与多媒体" : 15
```

## 10.5 Mermaid 思维导图 (Mindmap)

```mermaid
mindmap
  root((Typora 1.14.9))
    基础语法
      标题与目录
      列表与任务
      引用与提示框
    科学排版
      MathJax 公式
      化学方程式
      上下标与高亮
    可视化图表
      Mermaid
      Flowchart
      Sequence
    导入导出
      PDF / HTML
      Word / LaTeX
      Pandoc 集成
```

## 10.6 传统 Sequence 时序图 (`sequence`)

```sequence
Title: 传统 Sequence 语法测试
Alice->Bob: 你好 Bob，Typora 渲染正常吗？
Note right of Bob: Bob 正在检查渲染结果
Bob-->Alice: 一切正常，非常流畅！
```

## 10.7 传统 Flow 流程图 (`flow`)

```flow
st=>start: 开始
op=>operation: 执行渲染测试
cond=>condition: 是否全部通过?
e=>end: 结束

st->op->cond
cond(yes)->e
cond(no)->op
```

---

# 11. 高级与特殊语法 (Advanced & Special)

## 11.1 折叠详情块 (HTML `<details>`)

<details>
<summary>点击展开隐藏的测试内容（默认折叠状态）</summary>


这里是被折叠的内部区域：

1. 可以放置超长的日志或补充说明。
2. 支持内部使用 **Markdown 语法** 或 `代码片段`。

</details>

## 11.2 Emoji 表情符号

输入 `:emoji代码:` 自动联想与渲染：
:smile: :rocket: :tada: :sparkles: :white_check_mark: :warning: :bulb: :book:

## 11.3 原始 HTML 与多媒体嵌入

<div style="padding: 12px 16px; border-left: 4px solid #3498db; background-color: rgba(52, 152, 219, 0.1); border-radius: 4px;">
  <strong>自定义 HTML 容器测试：</strong> Typora 允许直接混写原生的 HTML 块级元素，用于实现更灵活的卡片或排版布局。
</div>


---

# 12. 测试检查清单 (Checklist)

为了确保 Typora 1.14.9 能够正常渲染上述所有内容，请按以下步骤核对：

1. 打开菜单栏 **文件 -> 偏好设置 (Preferences)**（macOS 为 `Typora -> 设置`）。
2. 切换到 **Markdown** 选项卡。
3. 在 **Markdown 扩展语法** 中勾选：`内联公式`、`下标`、`上标`、`高亮`、`图表`、`代码围栏`、`脚注`、`YAML Front Matter`。
4. 重启 Typora 后重新打开本文件，确认所有模块均无源码残留且排版美观。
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
                .any(|block| block.language.as_deref() == Some("python")),
            "示例需要带语言的代码块"
        );
        assert!(!parsed.quotes.is_empty(), "示例需要引用块");
        assert!(!parsed.tables.is_empty(), "示例需要表格");
        assert!(parsed.tasks.len() >= 4, "示例需要任务列表");
        assert!(parsed.headings.len() >= 5, "示例需要多级标题");
        assert!(!parsed.pictures.is_empty());
    }
}
