# GitG

GitG 是一个用 Rust 和 [CPUI](https://cpui.io) 框架编写的轻量级 Git 图形界面程序。CPUI 是纯 CPU 渲染的 Rust 原生桌面 UI 框架，不需要 GPU。

> 当前仓库处于项目脚手架阶段：只包含主窗口的基础布局（侧边栏、主内容区、状态栏），尚未实现真实的 Git 功能。

## 环境要求

- Rust 1.89+（推荐使用 [mise](https://mise.jdx.dev) 管理工具链，仓库已提供 `.mise.toml`）
- 支持 X11 或 Wayland 的 Linux 桌面环境，或 macOS / Windows

## 构建与运行

```bash
# 安装 .mise.toml 中声明的工具链
mise install

# 构建
cargo build

# 运行
cargo run
```

## 项目结构

```
src/
├── main.rs          # 程序入口，创建并运行窗口
├── app.rs           # 应用状态与 CPUI App 实现
└── ui/
    ├── mod.rs       # 界面整体布局
    ├── sidebar.rs   # 左侧仓库/侧边栏占位区
    ├── main_content.rs # 中间主内容区
    └── status_bar.rs   # 底部状态栏
```

## 许可证

[MIT](LICENSE)
