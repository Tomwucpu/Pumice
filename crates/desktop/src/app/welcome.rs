/// 首次启动展示的示例文档，内容与 `docs/design/prototype.html` 中的样例一致，
/// 用来让排版、代码块、表格与任务列表一眼可见。文档保持“未修改”状态。
pub const SAMPLE: &str = r#""#;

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
