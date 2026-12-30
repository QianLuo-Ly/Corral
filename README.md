# Corral

<img src="assets/corral_logo.png" width="132" align="right" alt="Corral logo" />

Corral 是用 Rust 写的 Windows 桌面图标分区工具：把散乱的桌面图标收进一块块半透明围栏，同时保留 Windows 原生图标行为（双击、选中、右键、拖放、排序全部由 Explorer 自己处理）。

原生 Win32 + CPU 自绘光栅，无运行时依赖，主程序约 2.5 MB。

> 详细架构（Mermaid 图解、模块地图、共享内存协议、DLL 钩子、踩坑清单）见 [架构说明.md](架构说明.md)。

## 功能

**围栏**

- 半透明面板 + 标题栏，配色 / 不透明度 / 标题栏位置（自动、顶部、底部）可调
- 拖动移动（屏幕边缘吸附、防重叠、工作区钳制），四边四角缩放（宽按图标列、高按图标行磁吸，图标多了自动长高）
- 贴顶卷折：围栏拖到屏幕顶边变成卷帘，悬停展开、移开收起（270 / 280 ms ease-in-out）
- 标题栏交互：单击文字行内重命名，拖空白区移动；悬停显示 `≡` 菜单 / `×` 删除
- 锁定围栏（单个 / 全部锁定、解锁），锁定后不可拖动缩放、不显示悬停控件
- 溢出滚动：图标超出可见行数时滚轮滚动
- 标签组：把一个围栏拖到另一个同页围栏上合并为标签组，点标签切换
- 多桌面页：最多 16 页，围栏可分配到不同页，托盘 / 右键菜单切换

**图标**

- 图标始终是 Explorer 的真实桌面项，只通过 `IFolderView2` 改位置，不搬图标、不自绘
- 拖入 / 拖出 / 跨栏：松手后自动归属，180 ms 滑入补间 + 落点高亮卡片；围栏内拖动可调整顺序；支持多选一起拖；Ctrl / Alt 复制拖动不改归属
- 自动归类规则：按名称通配符（逗号分隔，如 `*.lnk,报表`）把新图标归入指定围栏
- 9 种排序：无、名称、大小、项目类型、已修改日期、已创建日期、已添加日期、打开次数、分类
- 拖图标到贴顶卷折条上按住会自动展开

**外观**

- 色相 / 饱和度 / 亮度、自定义颜色、Mica 云母、图标着色、Chameleon 壁纸融合
- 设置窗口支持浅色 / 深色 / 跟随系统，修改即时生效

**隐私**

- 快速隐藏：双击桌面空白瞬隐全部图标与围栏（可把指定围栏排除），再双击恢复；首次弹出提示可勾选不再提示
- Peek 浮空：速隐状态下鼠标移到屏幕顶边临时浮出全部内容，移开自动收起
- 右键拖框：桌面空白处按住右键拖出选区，松手可「在此创建围栏」，框内图标自动归入

**Folder Portals**

- 围栏可绑定磁盘文件夹，内容区显示文件夹真实内容（图标 + 名称网格，可滚动、双击打开、右键菜单）

**其他**

- 托盘菜单、开机自启、单实例
- 桌面空白处右键原生菜单含「配置 Corral」，点击直接打开设置面板（Windows 11 新式右键菜单）
- 设置窗口 12 页：欢迎 / 外观 / 图标 / 卷折 / 隐私 / 页面 / 规则 / 布局 / 行为 / 门户 / 更新 / 关于
- 布局管理：备份 / 应用 / 导入 / 导出
- 多显示器、PerMonitorV2 高 DPI
- 退出整理：退出时按桌面当前排序自动整理图标回左侧；被强杀时注入 DLL 也会拉起 `--arrange` 清理现场
- 日志：按天文件 + panic / 未处理异常捕获

## 系统要求

- Windows 10 / 11（x64）
- 源码构建：Rust 1.85+（edition 2024）、MSVC 工具链；建议安装 Windows SDK（`rc.exe` 用于把 `assets/corral.ico` 编进 exe，缺失时只警告、不嵌图标）

## 安装

从 Release 下载 `Corral-Setup-<版本>.exe`。安装包声明要求管理员权限，双击启动时系统会弹一次 UAC；整个安装过程都在管理员进程内完成。默认安装到 `%LOCALAPPDATA%\Programs\Corral`，创建桌面 / 开始菜单快捷方式，写入卸载项与开机自启（注册 Explorer 启动加载项 `corral_sso.dll`，Explorer 启动时预装绘制钩子并拉起主程序，桌面迅速生效；同时保留当前用户的「登录时」计划任务兜底，绕过 Windows 11 对 `HKCU\...\Run` 的启动延迟队列；旧版 Run 项会在启动时自动迁移），并导入签名证书、注册桌面右键菜单扩展「配置 Corral」。装完自动启动的 Corral 以普通用户身份运行，不是管理员进程。

安装器参数：

| 参数 | 说明 |
| --- | --- |
| `--silent` / `/S` | 静默模式（装完且未指定 `--no-launch` 时自动启动 Corral） |
| `--dir <路径>` | 指定安装目录（不指定时：升级沿用已安装位置，全新安装用默认位置） |
| `--no-desktop` | 不创建桌面快捷方式 |
| `--no-autostart` | 不写开机自启 |
| `--no-launch` | 安装完成后不启动 |
| `--uninstall` | 卸载（把 exe 改名为 `uninstall.exe` 效果相同） |
| `--purge-config` | 兼容旧参数；0.6.0 起卸载始终彻底清理，无需该参数 |

安装 / 卸载前会自动优雅停掉运行中的 Corral。

卸载（「设置 → 应用」里卸载，或运行安装目录下的 `uninstall.exe`）是彻底清理、不保留任何用户数据：程序文件、桌面右键菜单包、快捷方式、开机自启与卸载注册表项、全部配置与围栏数据（安装目录 `data`、旧版 `%LOCALAPPDATA%\Corral` 与 `%APPDATA%\Corral`）、安装器临时文件、自签代码签名证书全部删除。卸载前会让 explorer 里加载的绘制钩子 DLL 自我卸载，释放 `data\dock` 下 DLL 的文件锁；卸载程序（安装包副本）同样声明要求管理员权限，启动时弹一次 UAC，注销 Explorer 启动加载项、删除机器级证书，删不掉的残留登记到重启后自动清除。安装 / 卸载全程各只弹一次 UAC（显示 Corral Setup），不再出现 PowerShell 授权框。

## 从源码构建

```powershell
cargo build --release
cargo build --release -p corral-dock   # 注入 explorer 的 DLL
```

`cargo build` / `cargo run` 只构建根 crate，**不会**重建 workspace 成员 `corral-dock` 的 cdylib。改过 `dock/` 后必须单独 `cargo build -p corral-dock`；DLL 内容变了需要重启 explorer 让旧模块卸载（调试时可用 `CORRAL_DOCK_DLL` 指向另起名字的 `corral_dock_devN.dll`，与正式版互不干扰）。

打包：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\package.ps1
```

版本号只在根目录 `VERSION` 文件里维护（改这一处即可）：打包脚本会自动同步两份 `Cargo.toml` 与架构说明，两个 `build.rs` 把同一值作为 `CORRAL_VERSION` 注入主程序和安装器，`Cargo.lock` 由 cargo 自动更新。产物为 `dist/Corral-Setup-<VERSION 里的版本>.exe`（安装器内嵌 exe 与 DLL）。

签名：打包会先给 `corral.exe` 与 `corral_dock.dll` 签名、再构建并签名安装器（内嵌的也是已签名文件）。证书是本机自签名代码签名证书 `CN=Corral Code Signing`（当前用户证书存储），首次打包自动创建并加入当前用户「受信任的根证书颁发机构 / 受信任的发布者」，所以本机安装 / 更新显示已验证发布者；换机器打包会重新生成该机证书。签名用 Windows SDK 的 `signtool.exe`（SHA256 + DigiCert 时间戳，失败时回退为不带时间戳或 `Set-AuthenticodeSignature`），所有产物签名后都会校验 `Valid` 才继续。

测试：`cargo test --workspace`。

## 使用

启动后托盘出现 Corral 图标：

- **新建围栏**：托盘菜单「新建围栏」，或在桌面空白处按住右键拖框。
- **移动 / 缩放**：拖标题栏空白区或边角；按住 Alt / Shift 临时关闭吸附。
- **图标**：从桌面拖进围栏自动归属，拖到桌面空白处释放即移出；围栏内拖动调整顺序。
- **贴顶卷折**：把围栏拖到屏幕顶边；悬停展开、移开收起。
- **快速隐藏**：双击桌面空白切换，恢复后再双击。
- **围栏 `≡` 菜单**：重命名、自动归类规则、视图、从"速隐"排除、隐私、不透明度、标题栏位置、调整间距、复制 / 粘贴 / 编辑颜色、背景颜色、排序方式、移动到页面、取消标签组、锁定、配置 Corral、Folder Portal、删除。
- **桌面空白右键**：Explorer 原生右键菜单（含「配置 Corral」，点击打开设置面板）；新建围栏走托盘菜单、框选或围栏菜单。

### 命令行

| 参数 | 作用 |
| --- | --- |
| `--settings` | 打开设置窗口（已有实例运行时唤起它的设置页） |
| `--config <path>` | 指定配置文件（默认 `<安装目录>\data\config.json`，程序目录不可写时回退 `%APPDATA%\Corral\config.json`） |
| `--shot <path>` | 不启动窗口，把当前配置渲染成 PNG 预览图 |
| `--restore` | 按快照还原桌面图标位置后退出 |
| `--arrange` | 按桌面当前排序整理图标后退出（不启动围栏） |
| `--dump-icons` | 只读打印桌面图标真实坐标与围栏归属后退出 |
| `--quit` | 请求运行中的实例优雅退出（清理裁剪、保存配置） |
| `--log` | 显示日志目录与当天日志文件后退出 |
| `-h`, `--help` | 帮助 |

调试参数（`--dock-info`、`--hover <id>`、`--nudge <id> dx dy ms`）与环境变量（`CORRAL_DOCK_DLL`、`CORRAL_LOG_DIR`）见 [架构说明.md](架构说明.md) 第 13 节。

## 数据与日志

默认都放在安装目录下的 `data` 文件夹里（安装到 D 盘就跟着 D 盘走，整个安装目录可直接备份 / 搬迁）；只有程序目录不可写（例如装进 `C:\Program Files`）时才回退原来的系统目录。环境变量 `CORRAL_DATA_DIR` 可强制指定数据目录。

| 内容 | 默认位置（`<安装目录>\data\` 下） | 回退位置 |
| --- | --- | --- |
| 配置 | `config.json`（v5；写临时文件再改名；损坏自动备份为 `config.json.corrupt-<时间戳>` 后退回默认） | `%APPDATA%\Corral\config.json` |
| 日志 | `logs\corral-YYYY-MM-DD.log`（保留 14 天） | `%LOCALAPPDATA%\Corral\logs\` |
| 注入 DLL 缓存 | `dock\corral_dock_<内容哈希>.dll`（升级自动换名，避免 explorer 复用旧模块） | `%LOCALAPPDATA%\Corral\dock\` |
| 更新下载 | `updates\` | `%LOCALAPPDATA%\Corral\updates\` |

旧版数据（`%APPDATA%\Corral\config.json`）会在首次运行时自动复制到新数据目录，原文件保留方便回退后自行清理。

改 `config.json` 前先退出 Corral（`--quit` 或托盘退出），否则退出时内存里的旧配置会把它覆盖回去。

## 检查更新

设置 → 更新页默认只显示当前版本、检查按钮与更新状态；更新源默认 `https://github.com/QianLuo-Ly/Corral`（走 GitHub `releases/latest`），自定义地址与私有仓库 PAT 收在「高级设置」里（令牌只发给 GitHub 主机；也支持自定义 JSON 清单 `{"version","url","notes"}`）。检测到新版本后下载 `Corral-Setup-<ver>.exe`（跟随 302、跨主机不带令牌）：

- **一键更新**：下载完成后自动以 `--silent` 运行安装包——安装器优雅关闭当前 Corral、替换文件并自动启动新版本，中途无需点击向导；
- **仅下载 / 立即更新 / 安装向导**：也可先只下载，再选择静默更新或逐步向导安装；「打开下载页」直接用浏览器打开 Release 页面。

## 与其他桌面围栏软件共存

如果系统里同时运行其他会接管桌面图标位置的软件，两者不能同时生效。Corral 启动时会检查常见同类软件的进程、explorer 已加载模块及相关注册表开关，检测到冲突只写警告日志、不会阻止启动——请先退出或禁用该软件后再使用 Corral。

## 文档

- [架构说明.md](架构说明.md)：整体架构、代码地图、启动 / 绘制 / 拖放 / 卷折链路、共享内存协议、DLL 钩子、常量与踩坑清单
- [CHANGELOG.md](CHANGELOG.md)：版本更新日志

## 许可证

[MIT](LICENSE)
