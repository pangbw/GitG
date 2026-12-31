# 演示环境（预览包与截图复现）

这个目录只放**外部条件**：把 GitG 跑起来、造演示仓库、在 Windows 宿主上截图与断言。
进度事件本身的可观测性（回调日志、发布点日志、`GITG_DEMO_PROGRESS` 注入开关）在代码里，
见 `src/demo.rs` 与 `GITG_TRACE_PROGRESS` / `GITG_TRACE_TOAST` / `GITG_DEBUG_LAYOUT`。
两边没有耦合，可以单独回滚。

## 为什么必须走 X11 后端

WSLg 的 Wayland 路径把 surface 报成可见窗口的 2 倍（`window=2200x1440` 而桌面窗只有
1100×720），所以任何 `--zoom` 都救不回来。`x11/run-x11.sh` 用 XWayland：

```sh
unset WAYLAND_DISPLAY
DISPLAY=:0 WINIT_X11_SCALE_FACTOR=1 ./target/debug/gitg --size 1138x779 <repo>
```

`1138x779` = 客户区 1100×720 加上 X11 装饰（左 38px、上 60px），截图后客户区正好完整。

## 目录

| 脚本 | 作用 |
| --- | --- |
| `x11/run-x11.sh` | X11 后端启动，默认补 `--size 1138x779`，日志写 `/tmp/gitg-app.log` |
| `x11/git-daemon.sh` | 起 `git daemon`（9418）+ 限速代理（19418，两个方向都限 1.5MB/s） |
| `repos/make-demos.sh` | 造演示仓库：01-dirty … 05-diverge、06-behind、07-rejected、08-firstpush、09-authfail、10-progress |
| `shots/capture.ps1` | 找到 GitG 窗口并 `PrintWindow` 存 PNG |
| `shots/click.ps1` | 按截图坐标点击（窗口原点从 `GetWindowRect` 取，不写死） |
| `shots/assert-rows.ps1` | 空闲帧与目标帧逐行比对，定位同步条/按钮区域 |
| `shots/assert-region.ps1` | 统计指定区域的颜色分布，用来确认某个控件真的在画面里 |

## 同步进度那一态怎么拍

`file://` 本地传输几十毫秒就结束，会被 worker 的「<150ms 不发 Job」规则抑制，
截图必然拍不到进度条。`10-progress` 用 `git://` + 约 114MB 的包 + 限速，实测一次 fetch
约 77 秒，进度回调与 Job 发布两侧都有记录：

```sh
GITG_TRACE_PROGRESS=1 bash x11/run-x11.sh /tmp/gitg-demos/10-progress
# 点「抓取」后轮询日志，出现「接收对象 x/403」再截图
grep transfer_callback /tmp/gitg-app.log | tail -3
grep "job progress publish" /tmp/gitg-app.log | tail -3
```

截图脚本不要用固定延时：轮询 `transfer_callback` 的计数增量，涨了再拍。

## 已知限制

- `GITG_DEMO_PROGRESS` 只造数据，证明不了 libgit2 回调那一段；那一段只能靠 `git daemon` 慢传输。
- 截图坐标里的装饰偏移（38/60）来自这台机器的 WSLg X11 装饰，换机器要重新量。

## 起慢传输

```sh
bash demo/x11/git-daemon.sh /tmp/gitg-net
```
