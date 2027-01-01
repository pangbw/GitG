# AGENTS.md

Rust + CPUI（纯 CPU 渲染）桌面 Git GUI，基于 git2。仓库文档、注释、提交信息均为中文；提交用 conventional-commit 风格（`feat(ui): …`、`fix(bar_b): …`），描述用中文。

## 命令（一律经 mise，工具链钉在 .mise.toml 的 rust 1.89.0）

```bash
mise exec -- cargo build            # 要求 0 warning
mise exec -- cargo clippy --all-targets
mise exec -- cargo test             # 全套 188 个测试(1.89.0 与系统工具链均绿)
mise exec -- cargo test <名称过滤>   # 单个测试
mise exec -- cargo run -- /path/to/repo
```

无 CI、无 rustfmt/clippy 配置文件；验证顺序 clippy → test。

## 测试注意事项

- 测试不只是单元测试：含 offscreen 渲染走查（`cpui::Offscreen` + 真实临时仓库 + worker），整套偏慢属正常。
- 各模块测试统一放在同级 `tests.rs`（如 `src/app/tests.rs`），生产文件末尾只有 `#[cfg(test)] mod tests;` 声明；新增测试写进对应 `tests.rs`，不要内联回生产文件。
- 临时仓库夹具在 `src/git/test_support.rs`；引擎/worker 测试直接驱动真实仓库。
- `src/fonts.rs` 的测试改**进程级** `GITG_FONT_DIR` 环境变量，靠 `src/fonts/tests.rs` 里的 `FONT_DIR_ENV_LOCK` 串行锁保护——勿删该锁，且新增读该环境变量的测试必须持锁，否则并行跑会互相污染。

## 架构约束（改动前必读）

- UI 层**不直接依赖 git2**：一切 Git 操作走 `GitEngine` trait（`src/git/engine.rs`），唯一实现 `Git2Engine`；错误统一为 `GitError`。
- 每个打开的仓库一个 worker 线程（`src/git/worker.rs`）：mpsc 命令 + `RepoEvent` 回传，读请求带 generation 计数器（新请求使旧结果失效），写操作串行且成功后自动刷新快照/元数据。
- `Snapshot` 在同一次索引读取中整体产出 HEAD/文件状态/冲突/操作状态，UI 原子替换——不要拆成多次下发。
- 业务逻辑尽量做成 `src/app.rs` 里的纯函数并配单元测试（提交按钮状态机、同步条状态优先级、词级 diff、导航等都是这样钉住的）。
- UI 模块按区域划分在 `src/ui/`（bar_b / sidebar / main_content / drawer / diff_view / sync_bar / modal），与 README「目录结构」一致。

## 运行时开关（已验证，勿猜）

- `GITG_ZOOM` / `GITG_SIZE` / `GITG_FONT_DIR`：启动参数优先于环境变量；zoom 合法域 0.25..=2.0。
- 观测日志：`GITG_TRACE_PROGRESS=1`、`GITG_TRACE_TOAST=1`、`GITG_DEBUG_LAYOUT=1`（只加日志不改行为）。
- `GITG_DEMO_PROGRESS=<n>` 单位是**步数**（每步 150ms），不是毫秒或百分比；只造数据，不走 libgit2 回调。
- Windows 宿主上窗口落地依赖 `set_zoom` 的副作用（`set_window_size` 不创建窗口），隐式分支恰好调一次 `set_zoom`，契约由 `zoom_calls` 单测钉住；验收窗口时至少等 12 秒再枚举。

## 不要做的事

- `KNOWN-PLACEHOLDERS.md` 列的是**故意**的占位/已知偏差（筛选按钮、添加工作树等），验收时不当 bug，也别顺手"修掉"。
- 字体是 `include_bytes!` 编进二进制的；`assets/fonts/` 仅供运行时回退路径，删了不影响启动。主题定制的单一入口是 `app::tuned_themes()`（`main.rs` 与 `apply_theme` 共用，防首帧重置回归）；`disabled_opacity` 统一钉在 0.5，勿改。
- 演示/截图脚本在 `demo/`（Windows 用 PowerShell 脚本，WSL 用 X11 脚本），细节见 `demo/README.md`；不要在其中硬编码坐标装饰偏移（38/59 是单机测量值）。