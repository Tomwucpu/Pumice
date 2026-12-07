# Pumice

Pumice 是面向 Windows 11 的原生 Rust Markdown 编辑器。

在 Windows 上安装 Rust MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK。Release 构建需要 SDK 中的 `fxc.exe`。若它不在 PATH，可把 `GPUI_FXC_PATH` 设为 SDK 的 x64 `fxc.exe` 完整路径。

```powershell
cargo run --release -p pumice
cargo test --workspace
```

使用标题栏打开文件、切换外观与进入设置，侧栏切换文件树和大纲。右下角切换实时和源码模式；Ctrl+F 查找、Ctrl+K 命令面板、Ctrl+\ 折叠侧栏。使用 Ctrl+V 粘贴剪贴板图片。保存与另存为可使用 Ctrl+S 和 Ctrl+Shift+S。

- [需求与验收](docs/requirements.md)
- [架构与数据流](docs/architecture.md)
