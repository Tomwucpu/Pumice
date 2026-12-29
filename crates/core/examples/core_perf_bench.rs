//! Pumice 核心层轻量性能基准（W1 / W2 / W3 / W4 门禁）。
//!
//! 运行方式：`cargo run --release --locked -p pumice-core --example perf_bench`

use std::{
    collections::BTreeSet,
    hint::black_box,
    time::{Duration, Instant},
};

use pumice_core::{
    BlockMetrics, BlockTree, Document, FindOptions, IndentOptions, Markdown, MarkdownOptions,
    OrderedListStyle, Rows, Selection, Table, UnorderedListStyle, count_doc_stats,
    count_doc_stats_from_markdown, find_matches_with, highlight_block, plan_list_indent,
};

fn median_ms(samples: &mut [Duration]) -> f64 {
    samples.sort();
    samples[samples.len() / 2].as_secs_f64() * 1000.0
}

fn bench_median<R>(iters: usize, mut f: impl FnMut() -> R) -> f64 {
    // 预热一次
    let _ = black_box(f());
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        let out = f();
        black_box(out);
        times.push(t0.elapsed());
    }
    median_ms(&mut times)
}

/// W1：~1 MiB 综合长笔记（标题、TOC、中英混排样式、嵌套列表、引用+公式、少量代码）
fn build_w1(target_bytes: usize) -> String {
    let mut out = String::with_capacity(target_bytes + 4096);
    out.push_str("# Pumice 长笔记性能基准\n\n[TOC]\n\n");
    let mut sec = 0usize;
    while out.len() < target_bytes {
        sec += 1;
        out.push_str(&format!(
            "## 第 {sec} 节：架构设计与增量维护\n\n\
            这是一段包含 **中文加粗**、*斜体说明*、`inline_code`、==重点高亮==、~~旧方案~~ 和 [参考链接](https://example.com/doc/{sec}) 的自然段，\
            同时夹杂 English words 与行内公式 $E = mc^2 + \\alpha_{sec}$ 用于模拟真实技术写作。\n\n\
            - 列表主项 {sec}.1：检查 `BlockTree` 与 `HeightTable` 边界\n\
              - 子项 {sec}.1.1：确认 **UTF-8** 字节坐标不越界\n\
              - 子项 {sec}.1.2：验证 ==软换行== 与缩进语义\n\
            - 列表主项 {sec}.2：保留 Typora 1.14.9 列表行为\n\n\
            > 引用提示：当文档增长至 1 MiB 以上时，行内扫描和块级更新必须保持线性或对数复杂度。\n\
            > 补充说明：公式 $\\sum_{{i=1}}^{{n}} x_i$ 与脚注引用[^{sec}]。\n\n\
            [^{sec}]: 第 {sec} 节的脚注说明文本。\n\n"
        ));
        if sec % 5 == 0 {
            out.push_str(&format!(
                "```rust\nfn section_{sec}(items: &[usize]) -> usize {{\n    items.iter().filter(|&&x| x > 10).sum()\n}}\n```\n\n"
            ));
        }
    }
    out
}

/// W2 / W3：密集技术文档（YAML、TOC、公式、转义管道表格、图片、代码块、脚注、`****` 分隔线）
fn build_w2(target_bytes: usize) -> String {
    let mut out = String::with_capacity(target_bytes + 4096);
    out.push_str("---\ntitle: Technical Spec\nauthor: Pumice\n---\n\n# 密集技术文档\n\n[TOC]\n\n");
    let mut sec = 0usize;
    while out.len() < target_bytes {
        sec += 1;
        out.push_str(&format!(
            "## 模块 {sec}：协议与渲染管线\n\n\
            段落 {sec} 包含 **强强调**、*斜体*、~~删除线~~、==高亮==、`fn parse()`、https://example.com/api/{sec} 与行内公式 $\\int_0^1 x^{sec} dx$。\n\n\
            ![模块图 {sec}](assets/diagram_{sec}.png)\n\n\
            $$\n\\nabla \\cdot \\mathbf{{E}} = \\frac{{\\rho}}{{\\varepsilon_0}} + {sec}\n$$\n\n\
            | 字段 | 表达式 | 说明 |\n\
            | --- | --- | --- |\n\
            | `col_a` | `a \\| b` | 第 {sec} 节含转义管道与 **加粗** |\n\
            | `col_b` | $x + y$ | 数值校验与 [链接](https://example.com/{sec}) |\n\n\
            ```rust\n// 代码段 {sec}\npub fn compute_{sec}(v: usize) -> usize {{ v.wrapping_mul(31) + {sec} }}\n```\n\n\
            ****\n\n\
            - [x] 任务项 A-{sec}\n\
            - [ ] 任务项 B-{sec}\n\n\
            参考脚注[^{sec}]。\n\n\
            [^{sec}]: 脚注内容 {sec}。\n\n"
        ));
    }
    out
}

fn build_w4a_relaxed_images(sections: usize) -> String {
    let mut out = String::new();
    for i in 0..sections {
        out.push_str(&format!(
            "段落 {i} **重点** 与 `code_{i}`\n\n![图示 {i}](assets/my folder/img {i}.png)\n\n![标准 {i}](assets/std_{i}.png)\n\n"
        ));
    }
    out
}

fn build_w4b_stars_hr(blocks: usize) -> String {
    let mut out = String::new();
    for i in 0..blocks {
        out.push_str(&format!(
            "第 {i} 段含 **粗体** 和 `code` 与 ~~删除~~\n\n****\n\n"
        ));
    }
    out
}

fn build_w4c_large_table(rows: usize, cols: usize) -> String {
    let mut out = String::new();
    out.push('|');
    for c in 0..cols {
        out.push_str(&format!(" Col{c} |"));
    }
    out.push('\n');
    out.push('|');
    for _ in 0..cols {
        out.push_str(" --- |");
    }
    out.push('\n');
    for r in 0..rows {
        out.push('|');
        for c in 0..cols {
            out.push_str(&format!(" R{r}C{c} **val** `k{c}` |"));
        }
        out.push('\n');
    }
    out
}

fn build_w4d_large_code(lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(&format!(
            "pub fn process_item_{i}(input: &str, count: usize) -> Option<usize> {{ /* comment {i} */ if count > 0 {{ Some(input.len() + {i}) }} else {{ None }} }}\n"
        ));
    }
    out
}

fn build_w4e_diff_tables(tables: usize) -> String {
    let mut out = String::new();
    for i in 0..tables {
        out.push_str(&format!(
            "### 表 {i}\n\n\
            | 键 | 语法 | 备注 |\n\
            | --- | --- | --- |\n\
            | k1 | `a \\| b` | **说明 {i}** |\n\
            | k2 | `c \\| d` | [link](https://example.com/{i}) |\n\
            | k3 | `e \\| f` | ==高亮 {i}== |\n\n"
        ));
    }
    out
}

fn run_doc_suite(name: &str, text: &str, options: MarkdownOptions, iters: usize) {
    let kb = text.len() as f64 / 1024.0;
    let doc = Document::new(text);
    let md = Markdown::parse_live(text, options, None);
    let metrics = BlockMetrics::default();
    let open = BTreeSet::new();
    let tree = BlockTree::build_with_active_blank(text, &md, &metrics, &open, None);

    let t_doc_rows = bench_median(iters, || {
        let d = Document::new(text);
        let r = Rows::new(&d);
        (d.len(), r.count(&d))
    });
    let t_parse = bench_median(iters, || Markdown::parse_live(text, options, None));
    let t_stats = bench_median(iters, || count_doc_stats(text, options));
    let t_stats_reused = bench_median(iters, || count_doc_stats_from_markdown(text, &md));
    let t_block_tree = bench_median(iters, || {
        BlockTree::build_with_active_blank(text, &md, &metrics, &open, None)
    });

    // 中部编辑位置（落在某段落内）
    let mid_byte = text.floor_char_boundary(text.len() / 2);
    let mid_line = doc.line_at(mid_byte);
    let mid_line_start = doc.line_start(mid_line);
    let mid_line_end = doc.line_end(mid_line);
    let mut edited_slice = doc.slice(mid_line_start..mid_line_end);
    edited_slice.push('x');

    let t_md_clone = bench_median(iters, || md.clone());
    let t_patch = {
        let mut times = Vec::with_capacity(iters);
        for _ in 0..iters {
            let mut copy = md.clone();
            let t0 = Instant::now();
            copy.patch(mid_line_start..mid_line_start, 1, true, 0, None);
            times.push(t0.elapsed());
            black_box(copy.blocks.len());
        }
        median_ms(&mut times)
    };
    let t_merge = {
        let mut times = Vec::with_capacity(iters);
        for _ in 0..iters {
            let mut copy = md.clone();
            let t0 = Instant::now();
            copy.merge_block_with(&edited_slice, mid_line_start..mid_line_end, mid_line, options);
            times.push(t0.elapsed());
            black_box(copy.styles.len());
        }
        median_ms(&mut times)
    };

    // 查找列表项所在位置测 plan_list_indent
    let list_pos = text.find("\n- ").map_or(mid_line_start, |p| p + 3);
    let t_list_indent = bench_median(iters, || {
        plan_list_indent(
            text,
            Selection::caret(list_pos),
            IndentOptions::default(),
            OrderedListStyle::default(),
            UnorderedListStyle::default(),
        )
    });

    let t_find_miss = bench_median(iters, || {
        find_matches_with(text, "NEVER_MATCH_TOKEN_XYZ_999", FindOptions::default(), 2000)
            .unwrap()
            .len()
    });

    println!(
        "\n=== {name} ({kb:.1} KiB, {} lines, {} blocks, {} spans, {} top_blocks) ===",
        doc.line_count(),
        md.blocks.len(),
        md.inline_spans.len(),
        tree.items.len()
    );
    println!("  Document::new + Rows::new       : {t_doc_rows:8.2} ms");
    println!("  Markdown::parse_live            : {t_parse:8.2} ms");
    println!("  count_doc_stats (旧全量)        : {t_stats:8.2} ms");
    println!("  count_doc_stats_from_markdown   : {t_stats_reused:8.2} ms");
    println!("  BlockTree::build_with_active    : {t_block_tree:8.2} ms");
    println!("  Markdown::clone                 : {t_md_clone:8.2} ms");
    println!("  Markdown::patch (纯修补)        : {t_patch:8.2} ms");
    println!("  Markdown::merge_block (纯合并)  : {t_merge:8.2} ms");
    println!("  plan_list_indent (ListDoc)      : {t_list_indent:8.2} ms");
    println!("  find_matches_with (miss)        : {t_find_miss:8.2} ms");
}

fn main() {
    let options = MarkdownOptions::default();

    let w1 = build_w1(1024 * 1024);
    let w2 = build_w2(1024 * 1024);
    let w3 = build_w2(2560 * 1024);

    run_doc_suite("W1 (1 MiB 长笔记)", &w1, options, 5);
    run_doc_suite("W2 (1 MiB 密集技术文档)", &w2, options, 5);
    run_doc_suite("W3 (2.5 MiB 超大技术文档)", &w3, options, 3);

    println!("\n=== W4 专项退化与极端单块 ===");
    let w4a_1 = build_w4a_relaxed_images(150);
    let w4a_3 = build_w4a_relaxed_images(450);
    let t_4a_1 = bench_median(7, || Markdown::parse_live(&w4a_1, options, None));
    let t_4a_3 = bench_median(5, || Markdown::parse_live(&w4a_3, options, None));
    println!(
        "  W4a 宽松图片 (150 -> 450, 3x)   : {t_4a_1:7.2} -> {t_4a_3:7.2} ms ({:.2}x)",
        t_4a_3 / t_4a_1.max(0.001)
    );

    let w4b_1 = build_w4b_stars_hr(400);
    let w4b_3 = build_w4b_stars_hr(1200);
    let t_4b_1 = bench_median(7, || Markdown::parse_live(&w4b_1, options, None));
    let t_4b_3 = bench_median(5, || Markdown::parse_live(&w4b_3, options, None));
    println!(
        "  W4b **** 分隔线 (400->1200, 3x) : {t_4b_1:7.2} -> {t_4b_3:7.2} ms ({:.2}x)",
        t_4b_3 / t_4b_1.max(0.001)
    );

    let w4e_1 = build_w4e_diff_tables(30);
    let w4e_3 = build_w4e_diff_tables(90);
    let t_4e_1 = bench_median(7, || Markdown::parse_live(&w4e_1, options, None));
    let t_4e_3 = bench_median(5, || Markdown::parse_live(&w4e_3, options, None));
    println!(
        "  W4e 差异表格 (30 -> 90, 3x)     : {t_4e_1:7.2} -> {t_4e_3:7.2} ms ({:.2}x)",
        t_4e_3 / t_4e_1.max(0.001)
    );

    let w4c = build_w4c_large_table(300, 8);
    let t_4c = bench_median(11, || Table::parse_with(&w4c, options.inline_math));
    println!("  W4c 300x8 表格纯解析            : {t_4c:7.2} ms");

    let w4d = build_w4d_large_code(2000);
    let t_4d = bench_median(11, || highlight_block(Some("rust"), &w4d));
    println!("  W4d 2000 行 Rust 词法高亮       : {t_4d:7.2} ms");
}
