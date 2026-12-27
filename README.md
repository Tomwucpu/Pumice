# Pumice

Pumice 是面向 Windows 11 的原生 Rust Markdown 编辑器。

在 Windows 上安装 Rust MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK。Release 构建需要 SDK 中的 `fxc.exe`。若它不在 PATH，可把 `GPUI_FXC_PATH` 设为 SDK 的 x64 `fxc.exe` 完整路径，或直接运行 `.\scripts\build-release.ps1` 自动探测并构建。

```powershell
cargo run --release -p pumice
cargo test --workspace
```

使用标题栏切换侧边栏、文件/视图菜单、外观与偏好设置（可在「快捷键」分组中自定义快捷键），侧栏切换文件树和大纲（Ctrl+O 打开文件、Ctrl+P 快速打开）。内容区左下角切换实时、源码与只读预览模式，右下角查看字数统计；Ctrl+F 查找、Ctrl+Shift+P 打开命令面板、Ctrl+Shift+L 折叠侧栏、Ctrl+K 编辑链接、Ctrl+Shift+M 插入公式块、Ctrl+Shift+C 复制纯文本。使用 Ctrl+V 粘贴剪贴板图片。保存与另存为可使用 Ctrl+S 和 Ctrl+Shift+S。

用标题栏的「+」新建标签，拖动标签排序或拖入编辑区开启左右分屏。左右合并按钮保留两栏文档。查找、侧栏高亮和状态栏跟随焦点分屏。Ctrl+N 新建标签，Ctrl+W 关闭窗口。

在实时模式中，点击已渲染的块级公式或 Mermaid 图表右上角工具栏的「预览」，可在编辑区内滚轮缩放、拖拽平移，按 Esc 关闭。

- [AI 协作约定](AGENTS.md) — 仓库分层、关键不变量与构建验证命令。
- [架构与维护指南](docs/architecture.md) — 模块职责、数据流、持久化、开发命令和修改入口。
- [功能范围与验收](docs/requirements.md) — 当前功能、回归场景、性能目标与验证范围。
