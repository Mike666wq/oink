# Oink Linux 修改预览版验证记录

2026-12-20 · 基线 `3e663a654b328193cef072972d4f26e32846cd09` · Ubuntu 26.04.1 amd64、GNOME 50.1 Wayland。安装与逐项功能对照见[中文说明](LINUX-WAYLAND.zh-CN.md)。

**结论**　构建、库测试和模拟安装通过。未安装到系统，未启动桌面窗口或请求实际控制权限，尚不能认定 Mac mini 与 Ubuntu 双向控制可用。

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

`oink_0.3.7-1~wayland1_amd64.deb` 共 15,701,072 字节。Ubuntu 与 Mac 的 SHA-256 均为 `046954734cb201717e9eac923593bc88a82334b67006940e822e44fa711d36f4`。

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
