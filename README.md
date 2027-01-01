# GitG

GitG 是一个用 Rust 和 [CPUI](https://cpui.io) 框架编写的轻量级 Git 图形界面程序。CPUI 是纯 CPU 渲染的 Rust 原生桌面 UI 框架，不需要 GPU。GitG 基于 `git2`（libgit2）实现仓库读写，面向日常的“看改动 → 暂存 → 提交 → 拉取/推送”工作流。

## 功能清单

### 仓库与工作树
- **Bar B 仓库标签栏**：同时打开多个仓库，点击切换，悬停显示关闭按钮（×），也支持中键关闭；「打开仓库」按钮或启动参数打开新仓库。
- **工作树标签**：展示当前仓库的工作树/分支、未提交改动数、ahead/behind 与无上游提示，点击非当前工作树可在该路径打开会话。
- **操作状态徽章**：合并中、变基中（含步骤计数）、Cherry-pick 中、Revert 中。
- **同步控件**：抓取、拉取（下拉选择「仅快进 / 合并 / 变基」三种策略）、推送（首次推送弹出设置上游确认框）。
- **索引指示器**：定时轻扫、显式刷新和写操作后显示索引中/完成/进度百分比。
- **主题切换**：Bar B 第一行右端 `◐/☀` 按钮在「夜航（深色）」与「晴昼（浅色）」之间运行时切换（不持久化）。

### 改动左栏
- **三段式列表**：冲突 / 已暂存 / 未暂存，空段自动隐藏。
- **行内增删统计**：行右侧显示 `+N −M` 与状态字母（为 0 的项弱化显示）；悬停时原位切换为暂存/取消暂存按钮。
- **行内悬停操作**：暂存、取消暂存；冲突行可「打开」外部编辑器。
- **段头批量操作**：非空的「全部暂存」（未暂存段）与「全部取消」（已暂存段）；冲突段不提供批量操作。按钮常驻淡色显示。
- **键盘操作**：`J/K` 移动选中行（跨段循环），`↑/↓` 移动焦点环（不循环），`Space` 对焦点行执行暂存/取消暂存，`Esc` 取消选中或退出编辑。
- **提交区**：多行提交信息输入框（首行主题，空行后正文）+「提交」按钮，按冲突、进行中的合并/变基、空消息、无暂存改动等条件禁用并显示原因；`Ctrl+Enter` 可在输入框内提交。
- **四状态覆盖**：有改动、工作区干净、冲突、未打开仓库空状态均可渲染。

### 提交图与徽章菜单
- **Git 提交图**：泳道式历史图，显示 HEAD/本地分支/远程分支/标签徽章、作者、相对时间与提交总数。
- **徽章浮层菜单**：点击本地分支徽章可检出、拉取、推送、合并、变基；点击远程分支徽章可抓取、合并、变基；`Esc` 或点击外部关闭。
- **提交详情**：选中提交后在底部抽屉查看作者、时间、父提交、增删统计与逐文件 diff。

### 底部抽屉与 diff
- **统一 / 并排两种 diff 模式**，可拖拽调整高度、双击或按钮折叠。
- **词级高亮**：对成对的删/增修改行做词级差异高亮（删行更深红、增行更深绿）；未成对的纯增删行不高亮。
- **改动概览条**：diff 正文右侧 5px 竖条，按位置与类型显示增/删色段；diff 总行数少于 30 行时隐藏。
- **冲突展示**：冲突文件中识别 `<<<<<<< / ======= / >>>>>>>` 标记并显示冲突计数。
- **二进制 / 超大 diff / 重命名无内容改动**等状态均有明确提示。

### 同步与冲突处理
- **同步条**：进行中进度（含阶段与百分比）、合并冲突态、变基冲突态、其他操作态、非快进推送被拒态。
- **继续 / 中止**：合并或变基中可继续或中止；存在未解决冲突时点继续会弹出提示框；中止前弹出确认框。
- **强制推送**：推送被拒后可先拉取，或打开 force-with-lease 确认框。
- **首次推送**：无上游时弹出设置上游确认框。
- **认证失败**：同步/推送失败时以错误 toast 提示（包含认证失败信息）。
- **弹框**：首次推送、force-with-lease、中止操作、冲突未解决继续受阻。

### 空状态与辅助
- **空状态页**：打开仓库按钮、最近打开列表（点击重开、× 移除并持久化）。
- **拖入打开**：把仓库文件夹拖入窗口即打开；拖入普通文件给出错误 toast。
- **定时轻扫**：空闲时每 1.5s 做一次轻量快照/元数据刷新；窗口重新获得焦点时刷新全部已打开仓库。
- **关闭仓库**：关闭标签会停止对应 worker 线程并正确切换到相邻仓库或回到空状态。

## 快捷键

| 快捷键 | 作用 |
| --- | --- |
| `J` / `K` | 在改动列表中向下/向上移动选中行（跨段循环，并联动抽屉） |
| `↑` / `↓` | 移动焦点环（不循环），供 `Space` 使用 |
| `Space` | 对焦点行暂存 / 取消暂存（冲突行提示先解决冲突） |
| `Esc` | 关闭弹框/徽章菜单；退出提交框编辑；取消选中 |
| `Ctrl+Enter` | 提交当前提交信息（满足提交条件时） |
| `F5` / `Ctrl+R` | 手动刷新当前仓库（快照 + 元数据 + 提交图），输入框聚焦时同样生效 |

## 架构

- **GitEngine trait**（`src/git/engine.rs`）：引擎契约，除 `open` 构造外所有方法 `&mut self`，错误统一为 `GitError`（不向 UI 泄漏 `git2` 错误）。`Git2Engine` 是唯一实现，UI 不直接依赖 `git2`。
- **Worker 线程 + mpsc + generation**（`src/git/worker.rs`）：每个打开的仓库独占一个 worker 线程，UI 通过 `RepoHandle` 发送命令，worker 通过 `EventRx` 回传 `RepoEvent`。读查询带 generation 计数器，新请求会使旧请求结果失效；写操作串行执行并在成功后自动刷新快照与元数据。
- **Snapshot 原子下发**：`Snapshot` 在同一次索引读取中同时生成 HEAD、文件状态、冲突列表与操作状态，经 `RepoEvent::Snapshot` 整体替换 UI 侧状态，避免半更新。
- **RepoEvent 事件表**：`Snapshot`、`Diff`、`Stats`、`CommitDiff`、`Graph`、`Meta`、`CommitDetail`、`OpFinished`、`Job`、`SyncProgress`、`Error`。UI 在 `GitGApp::process_events` 中消费并按当前选中对象过滤/修复选中状态。
- **状态与纯函数**（`src/app.rs`）：`GitGApp { repos, active, view }`、`RepoSession`、`ViewState`。提交按钮状态、同步条状态选择、行列表扁平化/导航、词级 diff、概览条分段、主题切换等都抽成纯函数并配有单元测试；offscreen 测试直接驱动真实仓库与 worker。
- **UI 层**（`src/ui/`）：`bar_b`（仓库/工作树/同步控件）、`sidebar`（改动三段+提交区）、`main_content`（提交图/徽章/空状态）、`drawer`（提交详情/文件列表/diff 容器）、`diff_view`（统一/并排 diff、词级高亮、概览条）、`sync_bar`（同步条各态）、`modal`（弹框）。

## 构建与运行

环境要求：Rust 1.89+（推荐使用 [mise](https://mise.jdx.dev)，仓库已提供 `.mise.toml`），Linux 需 X11/Wayland（或 macOS / Windows），以及 `pkg-config`/OpenSSL/GTK 等 `git2` 常见系统依赖。

```bash
# 安装工具链
mise install

# 构建（要求 0 warning）
mise exec -- cargo build

# 运行：可传入仓库路径直接打开
mise exec -- cargo run -- /path/to/repo

# 测试
mise exec -- cargo test

# Clippy 检查
mise exec -- cargo clippy --all-targets
```

不传仓库路径时会打开空状态页，可通过「打开仓库」或拖入文件夹选择仓库。

## 测试说明

当前测试套件包含 172 个测试，覆盖：

- **Git 引擎与 worker**：打开仓库、快照、diff（统一/重命名/二进制/截断）、暂存/取消暂存（含全部暂存/全部取消）、提交、提交图与分页、分支/工作树/操作状态、抓取/拉取三策略/推送（含首次推送设置上游、force-with-lease、非快进被拒、认证失败的错误映射——无端到端认证用例）、合并/变基/继续/中止、generation 失效与 worker 生命周期、逐文件增删统计与 stats generation 过滤。
- **UI 纯函数**：行扁平化与选中修复、J/K/↑↓/Space 导航、提交按钮状态机、同步条状态优先级与文案、推送入口判定、徽章菜单模型、词级 diff（空串、纯增删、改词、多处修改、Unicode）、概览条分段与阈值、批量操作按钮条件、主题切换状态。
- **Offscreen 渲染走查**：使用真实临时仓库 worker + `cpui::Offscreen` 验证有改动/干净/冲突/空状态、同步中/被拒/首次推送/合并冲突/认证失败 toast、抽屉统一/并排 diff、徽章菜单、拖入打开、最近列表、F5 刷新、运行时主题切换等路径均能渲染且不 panic。

## 已知限制

- **不执行 Git hooks**：引擎直接调用 libgit2 创建提交，不会运行 `pre-commit` / `commit-msg` 等 hooks；提交成功后的 toast 会提示「未运行 Git hooks」。
- **首版不做 hunk 级暂存**：只能整文件暂存/取消暂存，不支持按行/按 hunk 暂存；冲突需在外部编辑器解决后暂存标记已解决。
- **不回滚/重置**：暂不提供 reset、revert、checkout 文件等破坏性回滚 UI（仅支持合并/变基的中止）。
- **单窗口**：不做多窗口/标签页分离，所有仓库在一个窗口的 Bar B 中打开。
- **其他占位**：分支创建/删除、添加工作树、提交图筛选等入口为后续版本占位提示；主题选择不持久化；不做凭据输入 UI，认证依赖系统 credential helper / ssh-agent。
- **拖入只支持目录**：拖入文件仅提示错误，不解析为仓库。

## 已知遗留 / 待办

- 界面缩放：默认 1.0。WSLg 等把屏幕按整数 2× 上报、且合成器只给 1100×720 可见窗的环境下，请显式传 `--zoom 0.5` 或设环境变量 `GITG_ZOOM=0.5`（取值限 0.25..=2.0，非法值忽略并 warning；命令行优先于环境变量；只调用一次 set_zoom，幂等；宿主 exe 不设即 1.0）。启动日志会打印 [gitg] window=… scale_factor=… display_scale=… zoom=… applied_zoom=… source=flag/env/default monitor=…。 窗口初始尺寸可用 `--size WxH` 或环境变量 `GITG_SIZE` 指定（WSLg X11 装饰约占 38+59 像素，预览时用 1138×779 可得到 1100×720 客户区）。
- 字体：默认用编进二进制的 Inter + NotoSansSC（`src/fonts.rs`，解析顺序 内嵌 → exe 同级 `assets/fonts/` → 系统无衬线）。启动日志固定打印来源：`[gitg] font load ok path=… source=embedded|exe_dir|font_dir`、失败 `[gitg] font load failed path=… err=…` 加 `[gitg] font fallback=… -> 系统无衬线字体`，任何一步失败都不 panic。验收回退分支用 `GITG_FONT_DIR`：只在启动时读一次，设了就跳过内嵌，目录里没有该字体时走系统回退，路径不是目录时打 warning 回退内嵌。例：`GITG_FONT_DIR=/tmp/empty-gitg-fonts` → `[gitg] font_dir=/tmp/empty-gitg-fonts` / `[gitg] font fallback=NotoSansSC-Regular.ttf -> 系统无衬线字体`；`GITG_FONT_DIR=Z:/not/a/dir` → `[gitg] font_dir warning Z:/not/a/dir 不是目录 -> 回退内嵌字体`。
- 字体前提：把 `gitg.exe` **拷到空目录**（连同 `assets/fonts/`）才能验 `exe_dir` 那一支 —— 源码树里跑的时候内嵌永远命中，看不到回退。三级日志原文：
  ```
  [gitg] font load ok path=NotoSansSC-Regular.ttf source=embedded bytes=2521092
  [gitg] font load ok path=C:/some/empty-dir/assets/fonts/NotoSansSC-Regular.ttf source=exe_dir
  [gitg] font load failed path=NotoSansSC-Regular.ttf err=No such file or directory (os error 2)
  [gitg] font fallback=NotoSansSC-Regular.ttf -> 系统无衬线字体
  ```
- 窗口尺寸与缩放：顺序固定 **zoom → 写尺寸 → clamp**。真值来源是常量 `DEFAULT_LOGICAL=(1100,720)`（隐式）或显式 `--size`/`GITG_SIZE` 的请求值，两条路合流成同一次无条件 `set_window_size(逻辑)`，显式路径不经除法。日志 `[gitg] set window size 1100x720 logical source=default constant=true clamp_after=true`。未显式给缩放且 `scale_factor != 1.0` 时自动补偿：`[gitg] auto zoom 1.00 -> 0.50 (scale_factor=2.00 source=none)`；显式给了永远照办不叠加。clamp 只在未显式给尺寸时执行，比较统一到逻辑像素并标注单位：`[gitg] clamp window 2200x1440phys -> 1432x820 logical (work area 1440x852 logical, scale_factor=2.00)`。
  - **验收注意事项（两个坑都是实验三发换来的）**：① `set_window_size` 不创建窗口；Windows 宿主上窗口落地依赖 `set_zoom` 的副作用（值 1.0 即可，实测三发对照：不调→只剩辅助窗口，调→窗口出现）。所以隐式分支**恰好一次** `set_zoom(1.0)`，契约由 `zoom_calls` 的单测钉住。② 量窗口前**至少等 12 秒** —— 8 秒时枚举会只看到辅助窗口，误判成「窗口不出现」。③ 左栏比例用**净面板口径**：560/2200 = 25.45%，对应规格里的 280 逻辑 px；算上 13px 窗口边框是 573/2200 = 26.05%，别混用。
  - **验收截图用重试门脚本**：`demo/windows/acceptance-shot.ps1` —— 启动 → 等 12 秒 → 枚举窗口 → 主窗口不在位就重开，最多 5 轮。以窗口枚举为准，不以日志为准（抖动时两种日志一样）。它同时做了 `SetProcessDpiAwarenessContext(-4)`，量到的就是真实坐标，不用再乘 2。
  `source` 三取一：`embedded`（编进二进制）/ `exe_dir`（exe 同级 `assets/fonts/`）/ `font_dir`（`GITG_FONT_DIR`）。
- 测试工装（Windows，第二桌面）：`baseline-window.ps1` —— `CreateDesktop` 建私有桌面
  `GitGTest`，`CreateProcess` 带 `STARTUPINFO.lpDesktop` 起 gitg，窗口生在第二桌面、Owner 当前桌面
  零闪现零抢焦点；枚举一律走 `EnumDesktopWindows`（`EnumWindows` 是桌面作用域的，看不见别的桌面）。
  跨桌面抓图必须 `PrintWindow(hwnd, hdc, 3)`（`PW_CLIENTONLY|PW_RENDERFULLCONTENT`）拿真帧；
  `flag=1` 在非活动桌面全是 `#000000`（实测）。抓图进程自己要先
  `SetProcessDpiAwarenessContext(-4)`，否则 `GetClientRect` 给未缩放坐标。T20 的 40 轮数据
  （`0 PARKED/40`，严格读法见 `KNOWN-PLACEHOLDERS.md`）与逐轮落盘见外部预览包
  `t20-40rounds-2027-01-01.txt`（不在仓库内）。
- 符号字形（▷ / ◐ 等）目前是碰字体里存在的码位，后续应改为 cpui 图标组件；

## 目录结构

```
src/
├── main.rs              # 程序入口：窗口选项、字体、初始主题，运行 GitGApp
├── app.rs               # 应用状态、事件处理、快捷键、纯逻辑函数与测试
├── demo.rs              # 进度注入与可观测性开关（GITG_DEMO_PROGRESS 等）
├── fonts.rs             # 字体加载：内嵌 → exe 同级 assets/fonts → 系统回退
├── recent.rs            # 最近打开仓库列表的读写与去重
├── git/
│   ├── mod.rs           # 模块导出与 worker 启动辅助
│   ├── engine.rs        # GitEngine trait 与 GitError
│   ├── types.rs         # Snapshot / FileDiff / GraphPage / RepoMeta 等共享数据模型
│   ├── git2_engine.rs   # 基于 git2 的 GitEngine 实现
│   ├── worker.rs        # 仓库 worker 线程、命令/事件、generation
│   └── test_support.rs  # 测试用临时仓库夹具
└── ui/
    ├── mod.rs           # 窗口整体布局、toast、拖入提示
    ├── bar_b.rs         # 仓库/工作树标签、同步控件、索引指示、主题按钮
    ├── sidebar.rs       # 改动三段、悬停操作、批量按钮、提交区
    ├── main_content.rs  # 提交图、徽章与浮层菜单、空状态/最近列表
    ├── drawer.rs        # 底部抽屉、提交详情、文件列表
    ├── diff_view.rs     # 统一/并排 diff、词级高亮、概览条
    ├── sync_bar.rs      # 同步条进度/冲突/被拒/操作态
    ├── modal.rs         # 居中弹框
    └── row_style.rs     # 行配色与对比度
assets/fonts/            # 内置 Inter 与 Noto Sans SC 子集字体
```

各模块的单元测试从源文件内联 `mod tests` 抽到了同级 `tests.rs`，生产文件只保留 `#[cfg(test)] mod tests;` 声明。共 13 个：`src/main/tests.rs`、`src/app/tests.rs`、`src/demo/tests.rs`、`src/fonts/tests.rs`、`src/recent/tests.rs`、`src/git/{git2_engine,types,worker}/tests.rs`、`src/ui/{bar_b,diff_view,main_content,row_style,sidebar}/tests.rs`。

## 许可证

[MIT](LICENSE)
