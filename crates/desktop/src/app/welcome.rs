/// 首次启动展示的默认空白文档，保持“未修改”状态。
pub const SAMPLE: &str = r#""#;

#[cfg(test)]
mod tests {
    use super::SAMPLE;

    #[test]
    fn default_welcome_document_starts_empty() {
        assert!(SAMPLE.is_empty(), "首次启动默认文档应为空白");
        let parsed = pumice_core::Markdown::parse(SAMPLE);
        assert!(parsed.headings.is_empty());
        assert!(parsed.tables.is_empty());
        assert!(parsed.code_blocks.is_empty());
    }
}
