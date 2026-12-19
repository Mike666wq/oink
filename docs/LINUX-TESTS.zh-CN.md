# Oink Linux 修改预览版验证记录

2026-12-20 · 基线 `3e663a654b328193cef072972d4f26e32846cd09` · Ubuntu 26.04.1 amd64、GNOME 50.1 Wayland。安装与逐项功能对照见[中文说明](LINUX-WAYLAND.zh-CN.md)。

**结论**　构建、库测试、独立集成测试和模拟安装通过。未安装到系统，未启动桌面窗口或请求实际控制权限，尚不能认定 Mac mini 与 Ubuntu 双向控制可用。

## 自动化结果

Mac 上以 Node 26.13.1、npm 11.20.0 临时放宽安装时的 engine-strict。原 Tauri 前端构建成功，常规测试 1579 项、慢测试 3 项通过。Ubuntu 上 Rust 1.99.0 格式检查、工作区含测试编译检查、custom-protocol release 构建成功。仍有未使用变量和代码警告。

| 库 | 通过 | 默认忽略 |
| --- | ---: | ---: |
| oink-agent | 1164 | 27 |
| oink-audio | 225 | 12 |
| oink-autostart | 15 | 0 |
| oink-clipboard | 235 | 0 |
| oink-crash | 7 | 0 |
| oink-display | 99 | 0 |
| oink-foundation | 59 | 1 |
| oink-input | 262 | 1 |
| oink-linux | 3 | 2 |
| oink-locator | 65 | 4 |
| oink-network | 173 | 2 |
| oink-protocol | 5 | 0 |
| oink-routing | 458 | 3 |
| oink-telemetry | 38 | 3 |
| oink-test-support | 12 | 0 |
| oink-ui | 65 | 0 |
| oink-update | 47 | 0 |
| oink-winsvc | 73 | 0 |
| 合计 | 3005 | 55 |

库测试失败 0 项。仅统计各库最终汇总，未重复计入子进程。另行执行默认忽略项中的 3 项，全部通过，余 52 项未运行。此轮范围为 `--lib`，未完整运行独立集成测试和文档测试。

- 只读真机测试 `live_lock_query` 和 `live_fetch_displays` 通过。读取到 eDP-1 内屏 2560×1600、165.002 Hz、缩放约 133.33%、逻辑尺寸 1920×1200。未触发锁屏或更改显示布局。
- `manual_query_silent_udp_peer_has_five_second_budget` 通过，用时 5.01 秒。关闭端口的错误处理也通过常规回归。
- 单独复测的原生格式授权读取、拖放诊断、保留本地音频、富文本读取、双节点配对与路由等 5 项均通过，已计入上表。双节点测试使用本机网络和模拟输入、剪贴板后端。拖放诊断只检查记录内容。
- 前期出现文件描述符耗尽、文件重命名与目录边界、UDP 错误处理、音频默认值和剪贴板格式协商失败。修复后复跑库测试。仅在测试子进程调高文件描述符软限制。

```sh
npm run build --workspace apps/oink
npm run test --workspace apps/oink
npm run test:slow --workspace apps/oink
cargo fmt --all -- --check
cargo check --locked --workspace --tests
cargo build --locked --release -p oink-ui --features custom-protocol
(ulimit -Sn 16384 && cargo test --locked --workspace --lib --no-fail-fast -- --test-threads=8)
cargo test --locked -p oink-linux --lib -- --ignored --nocapture
cargo test --locked -p oink-network --lib manual_query_silent_udp_peer_has_five_second_budget -- --ignored
```

## 安装包检查

`oink_0.3.7-1~wayland2_amd64.deb` 共 15,706,964 字节。Ubuntu 与 Mac 的 SHA-256 均为 `3eb22df9069a4edd21a55eba45c2f6df1fe54cde7ab1a573744c23048e5050af`。

| 检查 | 结果 |
| --- | --- |
| dpkg-deb 读取与解包 | 成功。解包程序与 release 二进制逐字节相同，中文说明与仓库一致，许可清单非空 |
| ldd | 目标机未发现缺失的动态库 |
| desktop-file-validate | 退出码 0，提示 Utility 和 Network 双主分类可能使菜单重复 |
| 隔离目录运行 `--paste-as-file` | 正确拒绝非安装路径，仅验证程序加载与保护分支 |
| apt-get -s install | 仅新增 oink，升级 0、删除 0 |

构建后仅调整 Rust 注释并补充本报告，未变更功能代码。本报告保存在源码中。未重新构建 Mac 或 Windows 客户端。

## 尚未通过的验收

- 需要本地图形会话中的用户确认 GNOME 门户授权。待测真实配对、双向推边和返回、按住键鼠时暂停或断线、锁屏恢复、多屏缩放，以及文本、图片和文件目录双向复制。
- 主窗口、托盘、登录启动、Nautilus、扬声器与麦克风均待桌面验收。PipeWire 全局捕获、物理输出静音、完整多点手势和 Linux 自动更新仍有缺口。
- Linux 原生跨应用拖放未实现。当前门户没有提供任意源窗口的隐式抓取和对应事件序号，详见 [Wayland 的 start_drag 要求](https://wayland.freedesktop.org/docs/html/apa.html#protocol-spec-wl_data_device-request-start_drag)。

## 本轮独立集成与门户验证

本轮在 `~/oink-build/audit.VJTjAV4v` 隔离副本完成，工作树没有连接用户桌面，未读取真实剪贴板，也未接管真实键鼠。

- `oink-agent` 的 `input_permissions.rs` 5 项、`pairing_nodes.rs` 13 项、`full_pause.rs` 4 项、`emergency_stop.rs` 2 项、`hidden_cursor_escape.rs` 1 项、`link_scenarios.rs` 48 项全部通过。这里包含 `--include-ignored`，配对的 2 项慢测试以及 link 的 2 项慢测试也通过。它们使用模拟输入、模拟剪贴板、本机回环网络和临时目录。
- 协议独立测试 20 个文件全部通过，Python schema compatibility 18 项通过。
- 路由、投影、布局、网络传输、模拟启动测试共 27 项通过，含网络候选和路由边界的忽略用例。
- `oink-input`、`oink-clipboard`、`oink-linux` 库最终分别为 264、235、4 项通过，忽略项分别为 2、0、2。Linux jitter 并发窗口压力测试另行通过。
- 私有 D-Bus 门户矩阵 3/3 通过。分别模拟用户取消、只授予单项设备权限、空屏幕流。客户端均拒绝继续使用并保持不可用状态。
- 私有门户端到端调用覆盖 `RemoteDesktop.CreateSession`、`SelectDevices`、`ScreenCast.SelectSources`、`Clipboard.RequestClipboard`、`RemoteDesktop.Start`、坐标映射、按键和按钮注入、`InputCapture.CreateSession2`、`Start`、`ConnectToEIS`、`GetZones`、`SetPointerBarriers`、`Enable`、`Release`、`Disable`、`SelectionRead`、`SetSelection`、`SelectionWrite` 和 `SelectionWriteDone`。模拟 libei 设备发出激活序号为 87 的指针和按键事件，旧序号被丢弃，按下与抬起均被捕获，返回坐标被限制在最近的逻辑屏幕。
- Linux 剪贴板私有门户测试对中文文本、HTML、RTF、PNG 和文件 URI 读取后再写回，实际检查字节内容和 6 种 MIME 输出。会话关闭后旧请求失败，管道传输在撤销或 5 秒超时后结束。
- 目标机只读接口核对结果为 RemoteDesktop `version=2`，InputCapture `version=1`，Clipboard `version=1`，ScreenCast `version=5`。InputCapture 实际方法含 `CreateSession2`、`Start`、`GetZones`、`SetPointerBarriers`、`Enable`、`Disable`、`Release`、`ConnectToEIS`。上述方法签名和返回字段均按目标机 introspection 结果校验。

本轮发现并修复了几类阻塞。输入捕获现在要求键盘和指针能力同时获得，校验屏幕流的非空位置和尺寸，按激活序号接收 EIS 事件，限制越界返回坐标，门户错误和会话关闭会让状态失效。剪贴板读写现在检查会话代次和所有者变化，旧队列命令会拒绝，读写管道支持撤销、非阻塞和限时释放。暂停、锁屏、门户断线和 InputCapture 设备移除都会尝试释放已按下的键和按钮。

本轮构建的包是 `oink_0.3.7-1~wayland2_amd64.deb`，大小 15,706,964 字节，SHA-256 为 `3eb22df9069a4edd21a55eba45c2f6df1fe54cde7ab1a573744c23048e5050af`。解包二进制与 release 产物一致，动态库无缺失，APT 模拟安装只新增 Oink。构建仍有既有未使用变量和死代码警告。

这些测试不替代真实 Mac mini ↔ Ubuntu 验收。仍需用户在 GNOME 图形会话中确认 RemoteDesktop、ScreenCast、Clipboard 和 InputCapture 授权，再由用户在无敏感内容的窗口中实测双向推边、返回、不同缩放、锁屏恢复、文本图片文件剪贴板和音频。原生跨应用 Wayland 拖放、完整多点触控板、全局音频捕获和自动更新仍不属于本轮已通过项目。
