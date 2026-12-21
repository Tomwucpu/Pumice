# 公式渲染资源

- `mathjax/tex-svg-full.js`（MathJax `4.1.0`）提供核心模块、全量官方 TeX 扩展（`ams`、`amscd`、`begingroup`、`boldsymbol`、`braket`、`bussproofs`、`cancel`、`cases`、`centernot`、`color`、`colortbl`、`empheq`、`enclose`、`extpfeil`、`gensymb`、`html`、`mathtools`、`mhchem`、`noundefined`、`tagformat`、`textcomp`、`textmacros`、`unicode`、`units`、`upgreek`、`verb` 等）、SVG 输出组件、NewCM 基础字形与 mhchem 扩展字形，适用 Apache 2.0 许可证。许可证全文位于 `mathjax/LICENSE`。
- `mathjax/adaptors/liteDOM.js`（MathJax `4.1.0`）提供无头 `liteDOM` 适配器与 `serializeXML` 序列化能力，适用 Apache 2.0 许可证。
- `extensions/xypic.js`（XyJax-v3 / MathJax `4.1.0` 扩展）提供 `\xymatrix` 等交换图按需加载支持，适用 Apache 2.0 许可证（本项目本地复用自 Typora 1.14.9 `lib.asar`）。
- `newcm/svg/dynamic/*.js`（`@mathjax/mathjax-newcm-font@4.1.0`）提供按需加载的动态 SVG 字形分片（含 `double-struck` 内建 `0x1D7D8–0x1D7E1`，支持 `\mathbb{1}`），适用 Apache 2.0 许可证。
- `bboldx`、`bbm`、`dsfont` 依赖独立的 `@mathjax/mathjax-*-font-extension@4.1.0` 字形扩展包；在未随包离线置入 `fonts/` 目录前，`worker.js` 保持不启用这三个扩展包，避免缺失字形或触发联网请求。
- 公式中的 CJK 文本回退使用系统已安装中文字体按需映射（不打包内嵌 CJK 字体文件）。
