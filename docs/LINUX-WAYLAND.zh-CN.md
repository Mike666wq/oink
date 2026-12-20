# Oink Linux Wayland 修改预览版

2026-12-20，基于 oinkvm/oink `3e663a654b328193cef072972d4f26e32846cd09`（0.3.7）。这是用户 fork 的非官方修改版，沿用 Oink 的 React/Tauri 界面、Rust agent、设备身份、配对、加密传输、路由和设置。遵循 GPL-3.0-only、附加条款、NOTICE 和第三方许可。未发布上游版本。

**使用边界**　目标是 Ubuntu 26.04.1 amd64、GNOME 50.1、Wayland。当前适合隔离试用。没有在 Mac mini 与 Ubuntu 间完成真实配对、切屏、返回或复制粘贴验收。跨应用原生拖放仍缺实现。请保留本机物理键鼠以便随时暂停。

`wayland3` 按门户实际版本选择捕获接口。`wayland2` 在目标机启动后调用 CreateSession2 收到未实现错误，无法完成捕获授权。此前 `wayland2` 修复授权不完整、门户错误未传回、越界推边、旧激活事件和剪贴板管道阻塞等问题。私有 D-Bus 和 libeis 测试使用合成数据，不代表 GNOME 已批准控制。`wayland1` 对应原提交 `11796eb`，安装时请勿混用两版校验文件。

## 安装与首次使用

1. 在目标 Ubuntu 的本地图形会话中确认使用 GNOME Wayland。不要以 root 身份启动 Oink。进入 deb 所在目录，检查随包的 SHA-256 记录，再按需要安装。

   ```sh
   sha256sum -c oink_0.3.7-1~wayland3_amd64.deb.sha256
   sudo apt install ./oink_0.3.7-1~wayland3_amd64.deb
   ```

2. 在应用列表打开 **Oink（Linux Wayland 修改预览版）** 或运行 `oink`。前台和同一二进制的 `--service` 后台使用用户级本地 IPC。关闭窗口可保留托盘和共享，退出请用产品的退出命令。托盘取决于 GNOME 的 AppIndicator 支持。
3. 在 GNOME 自己的对话框确认键盘、鼠标和希望受控的显示器。RemoteDesktop 会话同时请求剪贴板，实际可用性由 `clipboard_enabled` 决定。InputCapture 是独立授权，用于 Linux 向外控制。当前实现先等待 RemoteDesktop 就绪。取消后可从设置的权限页再次请求。若门户被桌面重启或授权行未刷新，退出并重新打开应用。不要关闭锁屏、修改系统权限或借用其他工具的授权。
4. 在原设备页发现对端或手动添加地址，双方核对短指纹后配对。在屏幕排列中将 Ubuntu 放到 Mac 旁，先只测一个边界。若启用了同步系统排列，提交本机多屏布局可能临时调整 GNOME 显示器位置。仅需测试跨设备位置时可先关闭这项同步。
5. 先用空白文本编辑器验证指针、键盘、滚轮和返回，再开启需要的剪贴板类别和音频。避免在敏感输入框或真实工作文件上首测。若其他 KVM 也在接管边缘，无法据此判断 Oink 是否成功。此次构建没有操作 Deskflow 或 ClipBridge。

## 功能对照与验证范围

下表的“接入”表示存在平台代码或复用上游流程。自动化测试使用模型、模拟平台或本地节点。只有明确写明“真机”的行直接读取过 GNOME 桌面。

| 上游入口 | Linux 实现与验证 | 尚未验证或仍有差异 |
| --- | --- | --- |
| 主窗口、面板、托盘、关于、退出、重新打开 | 原 Tauri shell、菜单、状态图标、单实例 UI、后台启动及版本检查。WebView 资源随 release 内嵌 | 未在图形桌面逐窗点验，面板位置、焦点、托盘和主题跟随依赖桌面 |
| 设置、语言、快捷键、工具、开机启动 | 原设置模型和搜索，Linux 授权行，XDG 用户登录项，Nautilus 可选“粘贴为文件” | 全局快捷键在未被捕获时无法通过 EIS 观察。未实际注册登录项或文件管理器脚本 |
| 附近设备、手动地址、配对、撤销、加密链路、多设备路由 | 复用 oink-network、oink-protocol、oink-routing 和 agent。Linux 单独处理手动查询的已连接 UDP 错误 | 未在两个物理系统间测发现、防火墙、配对、重连、中继或并发控制 |
| Ubuntu 受控 | RemoteDesktop、ScreenCast 流坐标映射，HID 与 evdev、按钮、连续和离散滚轮 | 待授权。不会把未授权屏幕坐标投到第一块屏。无法全局查询 Wayland 指针，后端依赖最后观测或注入位置 |
| Ubuntu 主控、边缘切换与返回 | InputCapture（目标机 version=1，使用 CreateSession 一次授权，v2 才调用 CreateSession2 与 Start）、GetZones、外边界、EIS/libei、原捕获循环、Release 与光标恢复 | 待实际推边和返屏。屏障只在合成器授权激活后传入事件，不能等同全局钩子。按键重复、跨边时已按住的键与按钮需重点验证 |
| 暂停、断线、锁屏、恢复 | 安全代次、记录按键的释放路径、锁屏或未知状态拒绝新注入。真机读取 ScreenSaver.GetActive 成功 | 未执行真实锁屏、休眠或断网。门户失效后无法保证此前的抬起已送达。无 Linux 登录前控制、自动解锁或凭据注入 |
| 多屏、旋转、缩放、隐藏、配置方案 | 真机读取 eDP-1，2560×1600 对应 1920×1200 逻辑像素。Mutter 报告 ApplyMonitorsConfigAllowed 为真。提交位置前重读基线、校验序列号并先验证再临时应用 | 未对系统写入布局。镜像、热插拔、混合缩放和多屏重授权未实测。隐藏设备沿用 Oink 内部可见性，不关断物理输出 |
| 壁纸缩略图、轨迹、投影、通知 | GNOME 本地静态壁纸、GSettings 监听、Pango 渲染和桌面通知。叠加窗依赖 XWayland 的 ARGB 和输入穿透 | 未实测叠加遮挡及缩放。纯 Wayland 无 XWayland 时轨迹与投影不可用。动态 XML、远程壁纸和同 URI 文件替换未覆盖 |
| 触控板、手势、按键映射 | 接收滚动及部分高层手势转 GNOME 快捷键或 Ctrl 加滚轮 | 无完整原始多指接触、旋转、智能放大或 Linux 源端全局手势采集，快捷键受用户配置影响 |
| 双向文字、图片、富文本、文件与目录 | Clipboard 门户信号及管道，UTF-8、HTML、RTF、PNG、文件 URI，沿用上游内容提供者和文件命名空间。不轮询 wl-paste | 待真实应用互粘。单次门户读取最多 256 MiB，单次管道读写限时 5 秒。Linux 接收文件先落地再发布 URI，占用磁盘。无 Finder/File Provider 或 Windows 云占位符等价物。源文件改名回查限原父目录，目录外移动不保证恢复 |
| 粘贴为文件 | 安装后可在工具页主动启用，在 Nautilus“脚本”菜单选择 Oink - Paste as File。仅适用于本地文件夹和运行中的后台 | 默认关闭，不覆盖同名用户脚本。未实际点验 |
| 文字、图片、文件跨应用拖放 | 上游拖放协议、预览和代理逻辑保留，Linux `platform_dnd()` 仍返回 Unsupported | **未实现**。Wayland `wl_data_device.start_drag` 需要源窗口持有隐式按键抓取及对应 serial。当前 DragSpec 和门户未提供该凭据，XWayland 窗口也无法接管任意原生应用拖动。剪贴板测试不计作拖放 |
| 扬声器音频、输出选择、音质、麦克风共享 | PipeWire 的 pw-dump、pw-cat、pw-loopback 对接已有编码、播放与租约。目标机存在三个工具。Linux 新建原生设置默认保留本地播放 | 未听测、录音或建立真实虚拟节点。默认输出监听不支持全局捕获或静音物理输出，虚拟麦克风为临时节点，无常驻驱动安装或切换系统默认输入 |
| 日志、诊断、性能统计、更新 | 复用诊断与授权上报逻辑，使用 Linux 线程号，保留原许可页面 | 未验证崩溃上传。上游本地更新处理只接受 Mac/Windows 包，未建立 Linux 签名发布渠道。用经核验的 deb 手动更新 |

## 建议的实机验收顺序

- Mac → Ubuntu 及反向各重复推边与返回十次，记录边界、所在屏、缩放、首次授权结果和偏移。分别测试鼠标左右键、中键、侧键、触控板滚动、中文输入、组合键、长按和快捷键。
- 用无敏感数据的测试窗口按住 Shift 或鼠标左键，分别暂停、退出、断开对端、正常锁屏、恢复，确认本机能接管、对端没有粘键且锁屏期间不接受新输入。出现异常就停止实测并保留两端时间点和日志。
- 两端分别复制中文多行文本、HTML、PNG、同名文件、空目录、多层目录和大文件。核对字节和目录树，取消一次传输，确认不会覆盖已有文件或发生循环同步。拖放须另测，当前预期不可用。
- 开启音频转发时保留本地播放，选择默认输出，验证静音、音量、断线和恢复。仅在双方明确同意后验证麦克风和临时节点清理。

## 路径、卸载与构建

默认数据在 `~/.local/share/oink`，缓存位于 `~/.cache/oink`，日志位于 `~/.local/state/oink/Logs`。遵循对应 XDG 环境变量。日志可能包含设备名和路径，分享前先脱敏。卸载前先在应用内关闭登录启动与“粘贴为文件”，再退出并运行 `sudo apt remove oink`。卸载包不删除用户数据或配对身份。

使用仓库指定 Rust 1.99.0 和 Node/npm 版本。Ubuntu 需要 GTK 3、WebKitGTK 4.1、libei、D-Bus、OpenSSL、ALSA、Pango、Cairo 等开发文件，以及 pkg-config、编译工具、Python 3 和 dpkg-deb。本次在 Mac 用 Node 26.13.1 和 npm 11.20.0 临时放宽 engine-strict 构建前端，Ubuntu 使用用户目录的独立工具链和 sysroot，未替换系统软件。以下命令用于已有构建依赖的干净工作副本。

```sh
npm ci --ignore-scripts
npm run build --workspace apps/oink
npm run test --workspace apps/oink
npm run test:slow --workspace apps/oink
cargo fmt --all -- --check
cargo build --locked --release -p oink-ui --features custom-protocol
cargo test --locked --workspace --lib --no-fail-fast -- --test-threads=8
./scripts/build-linux-deb.sh
```

打包脚本读取 Cargo 的离线元数据和缓存中的许可文件。需先完整取得依赖。脚本只生成 deb，无安装钩子。测试并发较高时应关注进程文件描述符限额，默认 1024 曾触发 `Too many open files`。本次仅在测试子进程中使用 16384 的软上限。

参考 [上游 #166](https://github.com/oinkvm/oink/issues/166)、[RemoteDesktop](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)、[InputCapture](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.InputCapture.html)、[Clipboard](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Clipboard.html)、[Wayland 拖放约束](https://wayland.freedesktop.org/docs/html/apa.html#protocol-spec-wl_data_device-request-start_drag)。
