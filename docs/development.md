# 开发指南

## 环境与验证

使用 Rust stable。Windows 需要 MSVC 和 Windows SDK；macOS 需要 Xcode Command Line Tools。仅构建 Windows 安装包时需要 NSIS 3，修改 Windows 图标时需要 Python 3 标准库。

在仓库根目录运行：

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release --locked -p tray-app -p tm-windows --bins
node --test packaging/update/release.test.cjs
```

CI 在 Windows 和 macOS 执行这些检查，并检查 Windows ARM64 以及 macOS Apple Silicon / Intel 目标。发布脚本的测试需要 Node.js 20+，验证四个架构安装包的清单、校验和、草稿重试和上传失败处理，不会访问 GitHub。纯逻辑测试跨平台运行；真实桌面、性能计数器、网络采集等验收默认忽略，需要在对应系统上单独执行。

`Cargo.lock` 随仓库提交。常规构建使用 `--locked`，依赖升级时单独评估并提交锁文件变化。各 crate 是应用内部模块，设置了 `publish = false`。

## 代码结构

| 目录 | 职责 |
| --- | --- |
| `crates/tm-core` | 累计值差分、速率平滑、时间窗口聚合与共享颜色 |
| `crates/tm-diagnostics` | 主程序与助手共用的限量文件日志、UTC 时间和 panic 记录 |
| `crates/tm-sampler` | 采样接口与演示数据 |
| `crates/tm-macos` | nettop、应用归属、AppKit 菜单栏及性能采集 |
| `crates/tm-windows` | ETW 助手、命名管道、任务栏控件及性能采集 |
| `crates/tm-store` | SQLite 历史、恢复日志与 CSV 导出 |
| `crates/tray-app` | egui 界面、后台引擎、设置、自启与更新 |
| `assets` | 图标源文件与生成器 |
| `packaging` | Windows / macOS 打包和更新清单脚本 |
| `scripts` | macOS 打包、Windows 诊断及原生运行验证 |

诊断日志在打开窗口和数据库之前初始化；主程序和 Windows 助手分别写 `ui.log`、`helper.log`，每份最多 1 MiB 并保留三份备份。日志不依赖 SQLite，后台线程 panic 也经过同一个 hook。`--export-diagnostics` 在迁移、单实例锁和窗口创建之前执行；UI 导出运行在后台线程，系统检查有超时，Windows 检查脚本通过 `include_str!` 编入程序，不要求用户另行下载脚本。回归测试覆盖轮换、并发、子进程 panic、数据库损坏时导出及报告内容限制。采集缺帧满 4 秒会清除过期速率并记录 WARN、显示恢复状态，满 15 秒重建采样器；累计 30 秒仍未收到成功帧才升级为 ERROR，计时跨重建保留。连接、权限、协议和启动错误仍立即报告；历史持久化错误单独使用 `tramoing::store` 来源。采集专属弹框会在成功采样后显示“采集已恢复”，并保留原错误供导出。ERROR 记录进入有界通知队列，5 分钟内相同来源和内容去重；界面线程展示确认弹框，导出失败仅更新当前界面，避免递归通知。启动失败使用原生提示；GUI 进程的 panic hook 在同步日志后启动 `--report-error` 独立报告进程，绕过安装、迁移和单实例锁，启动失败则保留崩溃标记供下次打开提示。命令行导出/自启操作不弹框。

采样器向核心层提供累计值，核心层计算速率并按应用归并。采样线程保留最新快照供界面读取，每 5 秒将增量交给独立的历史工作线程，批次满时提前交接。数据库打开、恢复、写入、清理、合计和统计页查询都在历史线程执行，不阻塞实时采样。速率、窗口与历史使用同一源采样时间；积压帧按其年龄换算到本机日历时间，回填原秒桶和分钟。已经超出窗口的数据仍写入历史，但不会重新进入当前窗口或延长提醒；没有源时间戳时退回接收时间。导出和更新下载在独立后台任务中执行。

历史队列最多保留 4 批，采样端和历史线程各保留一批；每批上限为 4,096 条应用分钟记录、2 MiB 应用标识文本。采样侧只尝试非阻塞交接。历史线程的 SQLite 锁等待为 100ms，失败按约 5 秒周期重试，并将尚未提交的数据原子保存为恢复日志，成功后释放对应内存。恢复沿用日志 ID 和分钟的事务去重，提交后未能删除日志也不会重复计数；遇到数据库错误会结束本轮恢复，避免每份日志重复等待锁。正常退出先停止采样，再处理队列和最后一批；演示模式只用内存。数据库和恢复目录同时持续不可写且全部缓冲用尽时，保留已接收数据，明确报告无法保留的新增字节并标记历史不完整；实时速率继续刷新。

历史维护在确认保留期、首次打开数据库并恢复待写入数据后清理过期记录。配置读取失败时继续采样和写入，等到成功重读原配置后再清理。保留天数修改在下一次维护周期生效。清理成功后每小时执行，失败按 30、60、120、240、300 秒退避重试，之后保持 300 秒；错误不会被其他操作成功掩盖。历史打开、恢复、写入和合计查询失败时，顶部改为明确标注的“本次”累计；恢复成功后再显示 24 小时合计，真实零值仍显示“24h 0 B”。

24 小时合计固定查询包含当前未完分钟的 1,440 个分钟桶，不包含未来分钟。`Store::total_between` 通过单遍聚合获取下载/上传总量，避免分组排序与构造应用列表，同时保留每应用 `i64::MAX` 饱和、跨应用 `u64::MAX` 饱和的原有规则。有限范围导出使用相同分钟口径，在用户选择时固定边界；菜单提供最近 24 小时、7 天、30 天和全部历史。`--export` 保持导出全部，可用 `--export --range 24h`（也支持 `7d`、`30d`、`all`）选择范围；有限范围文件名包含范围标识。导出前用索引范围存在性查询检查是否有记录，不再为此计算全量汇总。

macOS 使用 `nettop -d -L` 的逐连接增量。每次启动采集器时跳过第一帧历史累计，之后逐行归属新增字节，再按应用累计后交给核心层。CSV 的端点和接口不构成稳定 socket 身份：UDP 接口可能变化，多个 socket 也可能共用端点；不能据此再次差分或合并取最大值。接口变化、连接暂时消失和重现不会重新计入该连接的历史累计。已有历史库中的异常分钟汇总无法据此精确还原，不自动改写。

代理回填的已计外网字节和待匹配客户端字节分别按产生帧保存，超过 8 帧后在匹配新流量前过期。代理后续的心跳、自更新或其他客户端流量不会延长旧账项的寿命；保留窗口内仍允许外网与回环样本先后到达。此规则改善应用归属，不改变外网总量，也不能消除短连接、代理链和 TUN 的采样限制。

重复启动通过单实例激活文件转发主面板、设置页和检查更新请求；`--check-update` 在已有实例运行时也会触发手动检查，不受自动检查开关、启动延迟和每日间隔限制。升级后的无人值守重启仍不会主动展开面板。

时间窗口保留原始秒桶，并为 1 分钟、5 分钟、10 分钟提醒和 1 小时维护滚动累计，避免每秒反复扫描历史；累计使用 `u128`，对外仍按 `u64` 饱和，保证极端流量过期后的统计正确。休眠超过完整窗口时直接释放失效应用历史。图标缓存将纹理、失败记录和待加载请求合计限制为 256 项，满额时淘汰最久未使用的已完成记录。

设置通过同目录临时文件原子替换；写入失败时保留待保存状态，以 1、2、4、8、16、30 秒的退避间隔重试，之后间隔保持 30 秒。每次重试读取最新设置，不能用旧失败快照覆盖后续编辑；面板关闭后仍会重试，正常退出前最后尝试一次。悬浮窗拖动继续合并到松手时保存，保存失败不会清掉共享重试状态。设置页会显示尚未保存，并在成功后恢复普通状态。

任务栏、菜单栏和游戏悬浮窗的性能监控使用相同的非阻塞启停生命周期。硬件查询和首次初始化都在工作线程中执行；关闭或更换温度配置时立即停用旧读数，保留至多一个退役线程，退出后由 UI 心跳按最新配置启动。退出程序不等待卡住的驱动查询，创建线程失败时每 5 秒重试。

可运行 `cargo bench -p tm-core --bench window_tracker --locked` 检查窗口统计开销。基准预填 64 个应用的一小时历史，每轮推入一秒数据并查询上述四个窗口，报告五次运行的中位耗时；它衡量窗口计算，不代表整机 CPU 占用。

Windows 使用独立的提权采集助手，主程序保持普通权限。两个可执行文件通过 `packaging/windows/resources.rs` 共享图标、版本信息和 manifest 构建逻辑。

Windows 网络控制使用独立的账户 SID 命名管道；拒绝远程客户端，DACL 限定当前账户和 SYSTEM，Medium 完整性标签允许普通 UI 写入，双方校验对端 exe 路径，客户端另外核验助手的提升状态。消息有长度上限和总超时，只有 List / Set 两类请求。统计管道复用同一访问控制和身份核验，拒绝远程连接；发送帧使用非阻塞写入和 5 秒截止时间，客户端停止读取后会释放连接。WFP 的专用持久 sublayer 包含按 ALE_APP_ID 匹配的四条 block 规则，增加/移除使用事务；没有关联 provider，避免缺少 auto-start 服务的 provider 在 BFE 重启后使规则禁用。规则状态从系统读取，缓存仅用于保留恢复入口，不能作为成功依据。

统计帧保留 `tramoing-v1` 管道名称：全部路径不超过 512 个 UTF-8 字节时继续输出 v1；出现更长的路径时使用 v2 的 `u32` 路径长度，完整保留应用身份。新版读取 v1/v2，旧界面遇到 v2 会报告不支持的协议版本，因此 Windows 主程序和助手必须通过同一安装包一起升级。路径上限为 98,304 字节，帧总长仍限制为 4 MiB；聚合器同时限制应用数和序列化字节数，极端超量条目进入明确的容量汇总行，保留总流量。常规 Windows 单测覆盖管道 DACL、对端拒绝、停止读取超时、重连及完整长路径；跨平台单测覆盖 v1/v2 和容量边界。

Windows 累计帧在可选时间戳后附带助手启动时生成的 128 位会话标识。引擎在管道重连或采样器重建后，只有会话一致且序号、源时间未回退时才继续原差分基线，补记助手仍保留的累计增量；源时钟映射锚与基线一起保留，速率按两帧源时间间隔计算，避免重连延迟变化造成网速尖峰。助手重启、身份未知的旧协议或位置回退仍重新建基线。应用重启不恢复上一进程的基线；助手已淘汰的闲置条目也无法追补。断线期间只有累计值，补记按断线前最后观测时间映射到历史分钟，避免在恢复分钟制造尖峰；无法精确还原断线期间各分钟分布。实时滚动窗口使用断线前的最后观测时间让补记流量过期，只有覆盖整个断线时段的窗口才计入整段流量。

Windows 安装器先在安装目录内暂存完整新版，再备份并替换主程序、助手、许可证和卸载器。文件替换或助手注册失败时恢复旧文件及原助手；恢复受阻则保留备份目录并提示位置，不删除最后可恢复的副本。快捷方式和版本注册信息在助手安装成功后更新。`powershell -ExecutionPolicy Bypass -File scripts/verify-windows-transaction.ps1` 通过隔离文件测试覆盖新装、文件占用和回滚失败。在提权的 Windows 测试机上，该入口还通过独立的计划任务文件夹验证任务定义、账户和运行状态的恢复。

当前标识统一为：数据目录及 Windows Run 值 `Tramoing`、计划任务 `TramoingHelper`、统计管道 `tramoing-v1`、ETW 会话 `Tramoing-Etw`、macOS bundle / LaunchAgent id `dev.guolongkang.tramoing`。Windows 安装脚本为 `packaging/windows/tramoing.nsi`。Rust 共用标识集中在 `tm-core::identity`；旧名称仅出现在明确的 legacy 识别、迁移、清理代码及其回归测试中。

数据迁移由主程序在打开设置、数据库和实例锁之前执行：锁住旧 UI，使用 SQLite 快照导入数据库（包括 WAL）、按缺失文件导入设置与 pending，最后写迁移标记；不覆盖新文件，保留旧目录备份。自启仅在旧项存在时迁移，禁用时同时清理旧项。Windows 安装器先停旧进程，注册新任务后清理旧任务、ETW、快捷方式、执行文件及注册项，主程序/助手必须成套升级。macOS 安装器接受旧 bundle 作为替换/回滚目标，新安装包只接受当前 id；旧程序内置更新器会拒绝新 id，首次跨标识升级需手动打开新版 DMG，之后恢复应用内更新。

## 菜单栏与任务栏显示配置

Windows 任务栏保留上下两行：标签、数值、单位和温度统一使用 Segoe UI 12 DIP 常规字重，方向箭头独立绘制。下载、上传、CPU 和 GPU 分别使用设置中的颜色，同一行的标签、数值、单位和温度保持同色；关闭彩色时整行按任务栏深浅主题使用中性色。网速数字保持固定小列宽，单位按当前两行实测宽度右对齐，消除多余的尾部空白；使用率和温度也按真实 GDI 字宽排列，不为 100% 和 150°C 长期预留空白。组间距为 6 DIP，标签后为 3 DIP，温度前与网速内容到 CPU/GPU 标签的间距一致（6 DIP 组间距加两侧各 1 DIP 边距），温度左对齐。总宽随读数或单位宽度调整，同宽文字刷新不改变布局；绘制、点击和拖动共用同一布局，较宽容器也不拉大组间距。透明背景保留灰度抗锯齿与最低命中 alpha，竖向任务栏需足够空间容纳当前最宽单组。

可设置 `TM_BADGE_REVIEW_DIR` 并运行 `cargo test -p tm-windows --locked badge::surface::tests:: -- --nocapture` 导出生产 GDI 渲染的 PPM 对比图。该方式不创建真实任务栏窗口，覆盖深浅主题、缩放比例、两组顺序、极值与缺失温度；原生点击与 Explorer 挂接需另行验收。

`Settings::tray_icon` 控制应用图标，`Settings::tray_badge` 控制实时网速，`performance_enabled` 控制 CPU/GPU；三个布尔开关相互独立。图标和网速默认开启，性能监控默认关闭。界面保留至少一个可点击入口；解析配置后若三项均关闭，则恢复图标，性能监控单独开启时不额外开启图标。

macOS 的应用图标、网速和 CPU/GPU 各使用独立的 `NSStatusItem`，分别控制可见性和点击锚点；关闭时隐藏并保留原生项，重新开启不会清空其身份。各项采用稳定的 autosave 名称，应用设置优先于系统保存的可见性。

保存时写入 `tray_icon=on|off`、`tray_badge=on|off`，不再写 `tray_mode`。旧 macOS 三档映射为 `(图标, 网速)`：`both/full → (true, true)`、`speed/compact → (false, true)`、`icon → (true, false)`。旧 macOS 文件虽然也保存 `tray_badge`，实际网速显示由 `tray_mode` 决定，因此迁移时后者优先；Windows 则优先使用显式 `tray_badge`，未提供时取旧模式的网速值。没有有效旧模式时使用显式网速值或默认值。旧 Windows 始终显示系统托盘图标，迁移时保留这一行为，不因旧 `tray_mode=speed/compact` 隐藏图标；只有新格式显式 `tray_icon` 才能关闭它。

`tray_icon` 键的存在标记新格式，新格式忽略旧 `tray_mode`，独立解析图标与网速；缺失或非法值使用默认值，重复键保留最后一个有效值。所有显示键读完后再合并迁移并检查可点击入口，结果不依赖不同键的行序。配置测试同时覆盖两个平台的旧值优先级、新旧键混合、独立组合与保存重读。

## Windows 游戏悬浮窗

`Settings::game_overlay` 独立保存启用状态、各项显示、配色、锁定、位置、字号和背景不透明度；默认关闭。`game_overlay` 模块按需创建置顶且不激活焦点的原生窗口，指标排列为单行，锁定时鼠标穿透，解锁可拖动。界面用 0–100% 调整屏幕可移动范围内的位置，100% 对齐右/下边缘；`x_percent` / `y_percent` 以 0.01% 为单位保存，默认 200 即 2%。`x` / `y` 保留虚拟桌面物理像素锚点来选择显示器，允许负坐标；拖动更新百分比和显示器锚点，屏幕变化时回到可见位置，重启恢复配置。下载、上传、CPU、GPU 和帧率分别保存自定义色，`auto` 使用悬浮窗深色背景的默认色；任务栏配色、开关及采样间隔不受影响。帧率项沿用 `show_fps` / `fps_color` 和原配置键，无需迁移用户的开关与配色。

悬浮窗设置的滑块和色盘拖动即时预览，松手时合并保存；键盘修改和普通开关立即保存，隐藏面板或退出时提交尚未保存的改动，原生窗口仅移动位置或切换锁定时复用现有位图。组件下载、暂停或待安装的操作入口不随温度显示或悬浮窗关闭而消失，关闭且空闲时不触发组件检查。

悬浮窗硬件采样使用独立的 `performance::Monitor`，需要时每秒采样，关闭后释放；温度组件仍遵循既有刷新周期和请求租期。关闭或切换温度时立即清除可见读数，由后台完成正在进行的查询并退出；旧线程退出前不创建新线程，快速开关最多保留一个活动或待退出的采样线程，退出应用也不等待这条查询。网络显示直接使用引擎的实时汇总，与主面板历史窗口选择无关。帧率使用配套管理员助手采集的 DXGI / D3D9 Present 提交速率：先探测前台 PID，首次获得有效帧数据后锁定该进程直到退出，切换到其他软件不改变目标；普通软件也可能产生帧事件。有有效读数时显示 `FPS 数值`，缺失、过期或采集失败时统一显示 `FPS --`，设置页提供采集故障详情。Present 提交速率不代表最终显示或生成帧率；Vulkan / OpenGL 暂无游戏 FPS 采集。关闭帧率项时停止请求并释放采集，异常退出由约 5 秒请求租期回收；开关状态的代际检查阻止旧请求在快速重开后重新发布读数。

FPS 工作线程在请求间每 100ms 检查候选前台或已锁定进程是否存活；启用及候选 PID 改变时立即请求，但不绕过失败退避。`Starting` / `NoFrames` 每 250ms 请求，`Ready` 每 500ms 请求，失败按 1 秒、2 秒封顶重试；间隔从请求开始计算，完成后至少留 50ms，不补发错过的请求。助手对新目标或从有效读数转为失帧的目标，在最多 3 秒内每 150ms 主动刷新 ETW 缓冲；已有有效读数或持续无帧超过此窗口后改为 500ms。计数器新增同一交换链至少 4 次成功 Present、事件时间跨度至少 100ms 的快速判定；同时保留至少 2 帧、跨度 250ms 的判定，以兼容低帧率。这些是调度和有效性参数，首次出数仍取决于目标是否提交帧、ETW 交付及助手状态，不代表实测首值延迟。

待配对 Present 达到容量时淘汰最旧项以恢复新渲染线程采样；保留一秒边界前的样本以容忍约 1 FPS 抖动，并在统一事件时间窗口内比较交换链，避免停止的旧高帧率链遮蔽当前链。

设置解析及纯逻辑测试不能替代原生验收。Windows 需检查：默认关闭及重启恢复、关闭后采样回收、任务栏独立开关和配色、单行布局及各项颜色、无边框游戏上方显示、锁定穿透和解锁拖动、百分比边缘对齐、多显示器负坐标及拔屏回位、切换到其他软件后保留已捕获进程、失帧或采集失败时清除读数并显示 `FPS --`、目标退出后重新探测。独占全屏不保证覆盖。真实 FPS 验证须使用同目录、同版本的主程序和管理员助手，记录游戏及图形接口，不以演示帧率作为结果。

## 语言与翻译

设置 → 通用中的语言下拉由 `crates/tray-app/src/i18n/locales.json` 生成，目前提供“跟随系统”、简体中文和 English。选择后即时生效并保存。`Lang` 是注册表中的语言标识，界面通过稳定的消息 key 取文案，不为每种语言增加枚举分支。

注册表中每个条目的字段如下：

| 字段 | 必填 | 含义 |
| --- | --- | --- |
| `code` | 是 | 稳定的语言代码，例如 `en`、`zh-CN`；写入设置文件 |
| `native_name` | 是 | 语言自身的名称，用于下拉选项 |
| `file` | 是 | `src/i18n/locales/` 内的 JSON 文件名，不接受目录路径 |
| `aliases` | 否 | 与该语言等价的代码数组，例如 `zh-Hans`；不能与其他代码或别名冲突 |
| `fallback` | 否 | 缺少某条译文时先尝试的已注册语言代码；不允许循环 |

增加语言时，在 `src/i18n/locales/` 新建翻译文件，再向注册表追加条目。例如法语可以注册为：

```json
{
  "code": "fr",
  "native_name": "Français",
  "file": "fr.json",
  "aliases": ["fr-FR"],
  "fallback": "en"
}
```

翻译文件是消息 key 到字符串的 JSON 对象，以 `en.json` 为基础补齐译文；英文是最终回退资源，必须保留。缺少的翻译条目按显式 `fallback` 链查找，最后回退英文。已有条目不能为空，不能使用英文资源里不存在的 key。`build.rs` 会验证并将资源嵌入二进制；新增或修改资源后需要重新编译，应用不会从用户目录动态加载语言包。现有 `zh-CN` 注册项也须保留，以兼容已有设置。

静态文案使用 `lang.t("message.key")`。含变量的完整句子使用 `lang.format("message.key", &[("name", name), ("amount", amount)])`，译文中写 `{name}`、`{amount}`；可调整参数顺序，但各语言的参数名称集合必须与英文一致。参数名使用 ASCII 字母、数字或下划线，不能以数字开头。需要显示字面量大括号时写 `{{`、`}}`。替换只解析模板一次，参数值里的 `{...}` 按原文显示；不要通过拼接多个译文片段固定某一种语言的语序。

“跟随系统”使用 macOS `NSLocale.preferredLanguages` 或 Windows `GetUserPreferredUILanguages` 的首选语言顺序，按代码/别名、逐级地区回退、已注册的同语言变体匹配，无匹配时使用英文。首次解析系统语言后缓存到当前进程，系统语言改变后重启应用生效；手动切换应用语言即时生效。主界面与启动错误弹框共用解析入口。字体加载独立于语言选择，找到中文字体不会改变系统语言结果。

设置文件保存 `lang=system` 或语言代码。旧 `auto`、`zh`、`en` 分别兼容为 `system`、`zh-CN`、`en`，下次保存使用新值；未知语言配置使用默认的“跟随系统”。语言代码比较忽略大小写，并接受下划线作为连字符。

相关验证命令：

```sh
cargo test -p tray-app --locked i18n::
cargo test -p tray-app --locked settings::tests::language_preferences_migrate_and_keep_stable_locale_codes
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

构建会检查资源格式、英文基础资源、别名冲突、回退链和参数一致性；测试另检查源码中直接使用的消息 key 是否存在英文译文，以及配置迁移、系统语言匹配和模板替换。增加语言后，还需在 Windows/macOS 验证字体字形、较长译文、菜单栏提示、错误弹框、下拉键盘操作和重启后的选择保留。目前正式资源只有简体中文与英文；右到左布局和复杂复数规则未专门实现，需要相应语言时应另行适配并验证。

## 隔离调试

`--mock` 不写持久流量历史，但界面设置仍会保存。使用 `TM_DATA_DIR` 隔离设置、日志和实例锁。

Windows PowerShell：

```powershell
$env:TM_DATA_DIR = Join-Path $PWD 'target\demo-data'
cargo run -p tray-app --locked -- --mock --show
Remove-Item Env:TM_DATA_DIR
```

Windows 调试界面时应使用上述 `--mock` 模式。直接运行 `target/debug/tramoing.exe` 并连接安装目录的采集助手会被进程身份校验拒绝：界面和助手必须来自同一目录，`TM_DATA_DIR` 只隔离数据，不改变管道的身份规则。验证真实采集时使用同一完整安装包部署的界面和助手；只替换或启动其中一个二进制不能完成升级验证。

macOS：

```sh
TM_DATA_DIR="$PWD/target/demo-data" cargo run -p tray-app --locked -- --mock --show
```

直接运行二进制可调试面板。验证 macOS 菜单栏位置、焦点、Space 和登录自启时，应打包 `.app`，再运行包内程序：

```sh
# Apple Silicon；Intel 将 arm64 改为 x64
./scripts/package-macos.sh --arch arm64 --no-dmg
TM_DATA_DIR="$PWD/target/demo-data" \
  ./dist/macos-arm64/Tramoing.app/Contents/MacOS/tramoing --mock --show
```

常用环境变量：

| 变量 | 用途 |
| --- | --- |
| `TM_DATA_DIR` | 覆盖配置、历史、日志和实例锁目录 |
| `TM_DB_PATH` | 单独覆盖历史数据库路径 |
| `TM_LOG=1` | 在默认持久错误日志之外，启用依赖库 INFO 日志并同步输出到 stderr |
| `TM_TRACE_FRAMES=1` | 查看窗口收起后的重绘情况 |
| `TM_TRACE_ICONS=1` | 查看图标加载情况 |
| `TM_NETTOP_BIN` | 覆盖 macOS nettop 可执行文件 |
| `TM_WINDOW=1m\|5m\|1h` | 设置初始统计窗口 |
| `TM_PANEL_Y` | 调整预览面板的纵向位置 |
| `TM_SCROLL` / `TM_SETTINGS_SCROLL` | 设置初始滚动位置 |
| `TM_TOAST` | 注入预览提示文案 |
| `TM_TRACE_LIST=1` | 查看列表布局尺寸 |
| `TM_TRACE=1` | 输出 macOS 菜单栏诊断信息 |
| `TM_TRAY_PNG` / `TM_PERFORMANCE_PNG` | 配合 `TM_TRACE` 保存 macOS 菜单栏离屏渲染 |
| `TM_CAPTURE_PPM` / `TM_CAPTURE_AFTER` | debug 演示实例保存面板渲染并退出；需设置 `TM_DATA_DIR` |
| `TM_CAPTURE_STATE=list\|empty\|timeout\|disconnected` | 配合截图模式验证无底部提示的列表、空状态和错误布局 |
| `TM_CAPTURE_STATE=export-menu` | 隔离演示实例预览导出范围菜单，不执行导出 |
| `TM_CAPTURE_STATE=network-add\|network-add-invalid\|network-add-offline` | Windows 添加应用面板：默认表单、路径错误、联网助手离线；仅注入演示状态，不修改系统网络规则 |
| `TM_CAPTURE_STATE=settings-general\|settings-statusbar\|settings-statistics` | 设置页三个页签；可配合 `TM_SETTINGS_SCROLL` 检查长内容，Windows 截图实例不创建任务栏统计项 |
| `TM_CAPTURE_STATE=settings-overlay\|settings-overlay-color` | Windows 游戏悬浮窗设置页或帧率选色面板截图；使用隔离 `TM_DATA_DIR`，不用于验证真实游戏 FPS |
| `TM_CAPTURE_STATE=error-prompt\|error-prompt-recovered\|error-prompt-saved\|error-prompt-busy\|error-prompt-failed` | 隔离演示实例验证采集中断、恢复和日志导出状态，不触发真实故障 |
| `TM_CAPTURE_STATE=update-ready\|update-download-failed` | 离线预览更新就绪与手动下载提示框，可配合临时设置切换语言和主题；不下载或安装软件 |
| `TM_CAPTURE_STATE=settings-color-download\|settings-color-gpu` | 打开下载或 GPU 选色面板，检查深浅主题和中英文布局 |

截图来自应用自身渲染，不代表真实桌面点击或焦点行为已通过验证。

## 原生验收

Windows 的独立命名管道测试包含在常规测试中，不连接用户正在使用的采集助手。以下项目按需运行：

```powershell
# 验证任务 XML，不注册或修改系统任务
cargo test -p tm-windows task_definition_passes_windows_scheduler_validation --locked -- --ignored --nocapture

# 读取真实 CPU / GPU 性能计数器
cargo test -p tm-windows native_cpu_and_gpu_return_percentages --locked -- --ignored --nocapture

# 在管理员终端复测 Windows CI 和 x64、ARM64 打包前共用的网络 ETW 测试。
# 它在独立会话中发送测试事件，核对实时消费者按 PID 累计的字节，并验证停止后能重新采集。成功结果应包含 1 passed。
cargo test --locked -p tm-windows --lib etw::tests::native_realtime_session_restarts_after_control_overwrites_properties -- --exact --ignored

# 需要交互式桌面，会临时创建任务栏控件
cargo test -p tm-windows native_child_lifecycle_and_clicks --locked -- --ignored --nocapture
powershell -ExecutionPolicy Bypass -File scripts\verify-windows-runtime.ps1 -Executable .\target\release\tramoing.exe

# 需要 NSIS 3；独立测试安装器回调，不提权、不操作正在使用的程序或采集任务
powershell -ExecutionPolicy Bypass -File scripts\verify-windows-upgrade.ps1

# 管理员终端：只阻断临时目录中的测试 exe 副本，失败时也尝试清理规则。
# 覆盖 TCP/UDP、IPv4/IPv6、本机回环代理路径、已有连接、同名不同路径、恢复和已删除 exe 清理。
cargo test -p tm-windows --test network_blocking wfp_blocks --locked -- --ignored --nocapture
```

断网功能的发布验收还应在安装后的普通权限 UI 上覆盖：断网/恢复、助手错误提示、电脑重启后规则生效、应用退出重启、系统代理/TUN、卸载清理。管理员原生测试不替代这些环境验收，也不修改用户正在使用的软件规则。

控制管道的两端权限验收入口也在 `network_blocking` 集成测试中：在隔离目录复制测试二进制为 `tramoing-helper.exe`、`tramoing.exe` 和 `probe.exe`，设置 `TM_CONTROL_VERIFY=1`；管理员运行前者的 `--exact control_pipe_server_child --ignored --nocapture`，普通权限运行后者的 `--exact control_pipe_client_child --ignored --nocapture`。服务端建立 `ready` 文件后客户端才连接；结束时创建同目录 `stop` 文件。服务端最多运行 90 秒，退出前清理测试目标规则；不应与正式新版助手同时运行，因为使用同一账户控制管道。

macOS：

```sh
cargo test -p tm-macos --test native_runtime live_nettop_waits_between_samples_without_spinning_on_stdin --locked -- --ignored --nocapture --test-threads=1
cargo test -p tm-macos --test native_runtime live_loopback --locked -- --ignored --nocapture --test-threads=1
cargo test -p tray-app live_macos_engine_recovers --locked -- --ignored --nocapture --test-threads=1
```

`live_nettop_waits_between_samples_without_spinning_on_stdin` 检查真实采集进程在每秒采样之间等待，并在回收子进程后核对 CPU 时间，捕获 stdin EOF 引起的忙循环。子进程 CPU 记账是进程级的，需单独运行并使用 `--test-threads=1`；允许 25% 单核占用以容纳连接数量和调度差异。

代理归属测试需要另行设置 `TM_TEST_PROXY`，会从 `speed.cloudflare.com` 下载 4 MiB 公共测试数据；它是诊断用例，已知部分代理环境达不到其客户端归属阈值，见[统计限制](troubleshooting.md#统计限制)。不要把全部 `--ignored` 测试作为通用 CI 门槛。

手动回归应覆盖：网速与 CPU/GPU 点击打开主展示页、设置后收起并重新打开、失焦收起、任务栏拖动排序、应用置顶/取消置顶及重启保留、空闲置顶项与时间窗口切换、图钉点击和行详情互不干扰、深浅主题、触控板滚动、高 DPI、多显示器和正常退出。

运行时日志导出提示是可关闭的辅助提示：从后台自动展开时，“暂不/关闭”、Escape 或遮罩点击会同时收起宿主面板；若用户原本已打开面板，只移除提示。导出期间仍可关闭，后台任务继续完成；失焦和托盘切换也不再被错误提示阻挡。提示仅在新的错误通知到达时触发展开，空轮询及导出完成不再次抢占屏幕。更新确认、安装中和重启中的关闭保护保持独立。

Windows 主动弹出面板优先使用可见托盘图标，否则使用可见的网速/性能任务栏控件；两个入口均不可用时，以鼠标所在显示器工作区右下侧作为备用锚点，不使用 macOS 菜单栏的顶部坐标。回归需覆盖隐藏托盘图标、只显示任务栏统计、Explorer 暂不可用、多屏负坐标、高 DPI，以及系统未授予前台焦点后关闭提示。

## 打包

版本统一读取根 `Cargo.toml` 的 `[workspace.package].version`。发布时修改该值、更新锁文件，再运行测试和打包。构建产物放在 `dist/`，通过 GitHub Releases 分发。应用构建产物和第三方依赖安装器均不提交到 Git。`static/dependencies/` 仅跟踪依赖清单和说明，已下载的安装器作为被忽略的本地缓存保留；远程兜底通过独立 `deps-*` Release 附件发布，不进入基础安装包。

Windows：

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1

# Windows ARM64；交叉编译时还需安装 Visual Studio 的 C++ ARM64 生成工具
rustup target add aarch64-pc-windows-msvc
powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1 -Architecture arm64
```

`-Architecture` 支持 `x64`（默认）和 `arm64`，分别指定 `x86_64-pc-windows-msvc` 和 `aarch64-pc-windows-msvc` 编译目标。脚本从 Cargo 返回的实际产物路径收集主程序和助手，兼容自定义 `CARGO_TARGET_DIR`，并校验两个 PE 文件的真实架构。暂存目录为 `dist/windows-<arch>/`，生成 `dist/Tramoing-<version>-windows-<arch>-setup.exe` 和对应的 `.sha256`，安装目录包含项目许可证。基础安装包不携带温度组件、.NET 运行时或 PawnIO 安装器；升级时保留已有的兼容 `sensors/` 目录。x64 构建在编译 Rust 前准备独立温度组件及其可信清单，ARM64 不构建该组件。安装器在修改现有安装前拒绝不兼容的架构；已有的 x64 程序在 ARM64 Windows 的模拟环境下仍可继续升级 x64 包。`.ps1` 和 `.nsi` 中的中文使用 UTF-8 BOM，以兼容 Windows PowerShell 5.1 和 NSIS。

升级逻辑位于 `packaging/windows/upgrade.nsh`，同样保存为 UTF-8 BOM。`verify-windows-upgrade.ps1` 编译并运行使用这些回调的独立安装器，验证首次安装保留向导、旧客户端升级跳过向导、自定义目录、等待旧进程退出、确认旧进程停止后的失败恢复和旧产品名迁移。等待退出的用例用 Rust 编译同架构的临时父进程，并核对其就绪信号；需要安装对应 Rust target 和 MSVC 生成工具。测试仅写入 `target/upgrade-test-<id>` 和独立的 HKCU 测试键，结束时清理测试键；发布工作流在 Windows 打包前运行。也可在 Actions 的 `Windows installer verification` 中选择架构单独运行，失败时保留安装器诊断文件。

macOS：

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./scripts/package-macos.sh --arch arm64
./scripts/package-macos.sh --arch x64
```

省略 `--arch` 时只构建本机架构，不受已安装 target 数量影响；显式 `--arch universal` 仍可生成本地通用包，自动发布只使用 `arm64` 和 `x64`。缺少指定的 target 时会报错并提示安装命令，不会悄悄改用其他架构。支持 `CARGO_TARGET_DIR`。产物为 `dist/macos-<arch>/Tramoing.app`、`dist/Tramoing-<version>-macos-<arch>.dmg` 和对应的 `.sha256`；包内应用仍名为 `Tramoing.app`。打包时校验 Mach-O 架构，部署目标默认为 macOS 11.0。生成 DMG 需要 Python 3.10+；打包脚本在 `target/dmgbuild-venv` 中安装固定版本的 `dmgbuild`，也可用 `DMGBUILD_PYTHON` 指向预先准备好的 Python 环境。`--no-dmg` 不需要此工具。

DMG 的中英文背景、Retina 图片和图标位置由 `packaging/macos/dmg-settings.py` 固定写入 `.DS_Store`，不需要 Finder 自动化授权或交互式桌面。背景源为 `dmg-background.svg`，修改设计后同步生成 700×460 的 PNG 和 1400×920 的 `@2x` PNG。安装器支持拖入 Applications，也支持从 DMG 双击应用后确认“安装并打开”；普通账户无法写入 `/Applications` 时，首次安装使用 `~/Applications`。已有安装优先沿用其路径，不会因权限不足悄悄另装一份。全新安装首次启动时等待菜单栏入口完成布局后展开主面板一次，失焦正常收起；已有安装升级或回滚后使用 `--after-update` 在后台启动，不自动展开。旧更新助手传入的 `--after-install` 由已有设置、历史或 `ui-started` 标记识别，避免重复展示；首次启动标记在主界面实例创建成功后保存，不依赖用户修改设置。

打包结束自动运行 `scripts/verify-macos-package.sh`：只读挂载并检查 DMG 完整性、签名、包内版本和二进制、Applications 链接、图标位置及 Retina 背景。原生安装测试随 macOS 的 `cargo test --workspace --locked` 执行，用隔离的临时签名应用检查暂存、版本核对和拒绝降级。手工验收应额外覆盖：DMG 双击安装和取消、拖拽后首次启动、旧版到新版自动更新、没有目录写权限、Gatekeeper 和安装后主面板。

默认仍为 ad-hoc 签名。正式发布可设置 `MACOS_SIGNING_IDENTITY` 为钥匙串中的 Developer ID Application 身份，启用 hardened runtime 和时间戳；设置 `MACOS_NOTARY_PROFILE` 为 `xcrun notarytool store-credentials` 已保存的凭据名称后，脚本提交应用和 DMG 公证并 stapler 附加票据。应用公证在制作 DMG 之前完成，SHA-256 在最后的签名和公证之后生成。密钥和凭据应配置在发布机器或 CI 的钥匙串中，不提交到源码；没有配置这些变量时不会宣称通过 Developer ID 签名或公证。

图标修改后保留源文件和生成产物：`assets/gen-icon.rs` 生成源图，macOS 脚本可生成 `AppIcon.icns`，`python assets/gen-ico.py` 生成 Windows `.ico`。普通构建直接使用仓库中的图标。

## 自动发布到 GitHub Releases

[Release packages](../.github/workflows/release.yml) 仅在 `kkltgood/tramoing` 运行。日常 `git push` 仍推送原仓库 `origin`；只有明确推送到 `opensource` 的版本标签才会自动发布。

| 操作 | 结果 |
| --- | --- |
| 推送分支代码 | 执行 CI 检查，不创建 Release |
| 向 `opensource` 推送 `v0.2.3` 这样的标签 | 检查版本、运行测试、打包四个系统/架构组合并发布 Release 和更新清单 |
| Actions → Release packages → Run workflow，`tag` 留空 | 试打包所选分支，安装包保存在该次运行的 Artifacts 中 14 天 |
| Run workflow 填入已存在的版本标签 | 重试该标签的发布；也可对失败的运行使用 Re-run failed jobs |

首次启用时先把工作流推送到开源仓库。然后在 [Actions](https://github.com/kkltgood/tramoing/actions/workflows/release.yml) 手动运行一次，`tag` 留空，确认四个构建任务都能完成打包。Windows x64 使用 `windows-latest`，Windows ARM64 使用 `windows-11-arm`，macOS Apple Silicon 使用 `macos-latest`，macOS Intel 使用 `macos-15-intel`；每个任务在对应架构上执行测试和打包。macOS 部署目标仍为 11.0，构建脚本会核验产物架构。工作流使用 GitHub 自动提供的 `GITHUB_TOKEN`，无需添加个人令牌；发布任务已声明 `contents: write` 权限。如果仓库或组织禁用了 Actions，需要先由仓库管理员启用。

换电脑后，发布流程仍由 GitHub Actions 执行，发起发布的电脑可以是 Windows 或 macOS，本机不需要构建 Windows 安装包。Git 的远端配置不会随代码迁移；若缺少正式发布远端，执行 `git remote add opensource https://github.com/kkltgood/tramoing.git`，保留 `origin` 作为日常开发仓库。

推送账号需要对 `kkltgood/tramoing` 有写权限。macOS 钥匙串中的开发仓库账号不一定有正式仓库权限；可安装 GitHub CLI（`brew install gh`），运行 `gh auth login --hostname github.com --git-protocol https --web`，在浏览器中登录有发布权限的账号。随后用 `gh api repos/kkltgood/tramoing --jq '.permissions.push'` 确认结果为 `true`。使用不同账号时，登录过程中若询问是否配置 Git 凭证助手，选择 No，再将凭证助手仅配置给正式仓库：

```sh
git config --local credential.https://github.com/kkltgood/tramoing.git.helper ''
git config --local --add credential.https://github.com/kkltgood/tramoing.git.helper '!gh auth git-credential'
```

macOS 系统代理不一定会被 Git 或 GitHub CLI 使用。若终端无法连接而浏览器正常，可在确认本机代理端口后为 `opensource` 单独设置 `git config --local remote.opensource.proxy http://127.0.0.1:7897`，并在 `gh` 命令前添加 `HTTPS_PROXY=http://127.0.0.1:7897`；换了端口时同步修改，不再使用代理时通过 `git config --local --unset remote.opensource.proxy` 清除。

发布步骤（以 `0.2.3` 为例）：

1. 确认根 `Cargo.toml` 的 `[workspace.package].version` 是准备发布的版本，并同步更新 `Cargo.lock` 中的工作区版本。可运行一次 `cargo check --workspace` 更新锁文件，再执行常规检查。将本次更新说明保存为 `docs/releases/v0.2.3.md`，发布脚本会用它生成 GitHub Release 正文和 `latest.json` 中的更新说明。文件缺失或为空时回退到 GitHub 自动说明。
2. 提交要发布的代码并推送分支和标签：

   ```sh
   git push opensource main
   git tag -a v0.2.3 -m "Release v0.2.3"
   git push opensource v0.2.3
   ```

3. 在 Actions 查看构建进度，成功后到 [Releases](https://github.com/kkltgood/tramoing/releases) 下载。后续发布请替换为新的版本号。

不要对 `opensource` 使用 `git push -u`，以免改变日常开发的上游。标签必须与 Cargo 版本完全一致，格式为 `v主版本.次版本.补丁版本`；当前 Windows 安装器要求三个版本分量均为不超过 65535 的非负整数，因此此流程暂不发布预览版本标签。

每次主程序 Release 包含四个安装包、各自的 `.sha256` 以及 `latest.json`，共九个附件。温度组件使用独立版本及 `sensors-v<version>` Release；主程序更新复用已有组件，不因为主程序版本变化重复分发依赖：

| 安装包 | 适用设备 | 更新清单平台键 |
| --- | --- | --- |
| `Tramoing-<version>-windows-x64-setup.exe` | Windows 10/11，Intel / AMD 64 位 | `windows-x86_64` |
| `Tramoing-<version>-windows-arm64-setup.exe` | Windows 11，ARM64（如 Snapdragon） | `windows-aarch64` |
| `Tramoing-<version>-macos-arm64.dmg` | macOS 11+，Apple Silicon（M 系列） | `macos-aarch64` |
| `Tramoing-<version>-macos-x64.dmg` | macOS 11+，Intel | `macos-x86_64` |

Windows 包均包含同架构的主程序和采集助手。`latest.json` 包含版本、发布说明、日期以及四个平台各自的下载地址、SHA-256 和文件大小。已有客户端的平台键保持兼容，旧 macOS 通用程序升级后会下载与当前运行架构一致的专用 DMG；在 Rosetta 或 Windows x64 模拟环境下运行的程序继续选择 x64 包，需要切换到 ARM64 时手动安装对应包。

所有平台的格式、测试、Clippy 和打包都通过后，发布任务再次核对全部八个输入文件及 SHA-256，再创建草稿、生成清单、上传全部九个附件并公开 Release。缺少任意架构的安装包或校验文件都会停止发布。清单中的安装包地址固定到本次版本标签，避免下一次发布时下载到不同文件。打包失败不会发布；上传失败会保留草稿供重试。已经公开的同版本 Release 不会被覆盖，需要修复时发布新版本。历史 Release 保留原有文件名；新的拆分包从采用此流程的下一版本开始提供。当前项目不支持 Linux，因此不生成 Linux 安装包。

Windows 安装程序暂未配置代码签名；macOS 的 ad-hoc 签名不等于 Developer ID 签名和公证，系统仍可能显示来源或安全提示。

## 更新源

默认更新源为 `https://github.com/kkltgood/tramoing/releases/latest/download/latest.json`，源码构建和官方安装包均可直接使用，不需要 GitHub 令牌，也不占用 GitHub API 的匿名请求配额。上面的发布流程自动提供该附件。首次发布带清单的版本前，检查会提示“更新清单尚未发布”，不会误报已是最新版。

新安装默认 `update_check=on`；旧配置已有的 `update_check=off` 会保留。设置 → 通用 → 启动与更新显示上次发起检查的本地时间及结果。发起请求时先保存时间，结束时保存检查结果；进程中途退出或升级前只有时间记录，不会显示为检查成功。这里记录的是版本检查，而不是后续下载或安装的结果。程序运行且系统未休眠时，启动满 10 秒才判断是否到期，距上次检查不足 24 小时不会自动再查。手动检查使用该区域的“检查更新”按钮，或启动时传入 `--check-update`，不受自动检查开关和间隔限制。`--mock` 不自动检查新版本，但仍可显式手动检查。

手动与自动检查共用同一流程。发现新版本且清单有本平台的下载地址和有效 SHA-256 时，立即在后台下载；没有可用安装包时，用户仍可手动打开发布页。已有安装包等待确认（`Ready`）时仍参与上述 24 小时自动检查，也可手动检查。检查期间保留原安装包和确认框；清单版本相同、更旧、缺少兼容安装包或检查失败时，原任务和延后安装选择继续保留。只有版本优先级严格高于待安装版本、且有当前平台可校验安装包的更新才会进入替代下载。

下载没有总时限，连接和读写分别设置超时。首次尝试失败后最多自动重试 8 次，依次等待 2、4、8、16、30、30、30、30 秒。同一轮中收到新数据不会重置次数；意外退出后的自动续传沿用本轮剩余次数。耗尽后暂停并提示手动下载：用户可打开浏览器前往发布页，也可点“继续下载”，复用可用的部分数据并开始新一轮重试。两种选择都不会让应用跳过校验。

下载缓存按版本、平台和预期 SHA-256 隔离，使用独占文件锁、HTTP Range / If-Range 和强 ETag 续传；拒绝压缩响应和错误的范围，服务端返回完整文件时从零写入。只有通过完整校验后才原子替换可安装文件。下次启动时，完整的本地安装包会先离线复验。没有旧包可回退时，本版记录为下载中的任务若因进程意外退出而中断，会自动续传；明确暂停、重试耗尽或旧版未记录下载状态的不完整任务不会自动联网，需手动继续。

包校验通过后弹框询问是否重启。选择“重启并更新”，或下次启动执行之前记录的安装选择时，都会先做最多 5 秒的最新版检查，再进入安装校验。已有确认框在检查中保持显示，展示检查状态并禁用确认和延后按钮；清单未提供更高的兼容版本，或离线、超时等原因导致检查失败时，继续安装本次已经授权的原版本。发现更高兼容版本则先下载并校验新版，完成后重新询问。选择“下次启动时更新”只授权当时的那个更新包；下次启动先复验缓存，该请求只使用一次，失败不会在之后每次启动时反复拉起安装器。新版不继承旧版的立即安装或 `NextLaunch` 授权，必须重新确认。没有做过选择的已下载包只提示，不会擅自安装。

替代下载期间保留旧安装包及其任务记录。新版下载、完整校验和新任务元数据提交全部成功后，才将新版作为待安装目标并后台清理被替代的旧包。替代下载失败、被暂停，或进程中断后发现新版尚未完成时，会恢复旧任务并在后台复验旧包；复验成功后提供“重试最新版”和“安装已下载版本”。后者明确使用旧包，跳过再次查询清单，但仍执行安装前文件校验。回退本身不会自动启动旧安装器。

每次进入安装流程都会在后台按当前任务保存的大小和 SHA-256 再次校验。Windows 在校验至 UAC/安装器启动期间持有禁止写入、删除的文件句柄，并锁定祖先目录以阻止路径被替换；macOS 先创建独立副本、校验副本后再挂载。校验失败不启动安装器，保留错误和重试入口。启动时后台清理已安装版本及更旧版本的已识别更新缓存，恢复已提交的待安装包后也会重试清理被它替代的更旧缓存。替代清理仅处理比已就绪版本更旧的缓存。两种清理均跳过正在使用或被锁定的文件、未知内容与符号链接，不递归删除目录；旧包暂时被锁定时留到下次启动重试，不影响已就绪新版的安装。

Windows 以 `/UPDATE /APP_PID=<当前进程> /D=<当前程序目录>` 启动安装器。NSIS 要求 `/D=` 为最后一个参数，含空格时也不加引号。UAC 取消或启动失败时保留当前程序和下载包，界面显示重试入口；启动成功后程序正常退出并提交历史，安装器最多等待 15 秒，超时不改动安装文件。随后更新主程序及助手，只显示进度页，成功后通过 Explorer 以普通权限重新启动，保留配置、历史和自启设置。

Windows 升级始终保留用户选择的安装目录。已有自定义目录未通过权限检查时，先规划原地权限修复，确认属于支持的本机目录并向用户展示影响范围，再由用户明确授权执行。共享祖先仅调整目录本身的替换权限，保留对子目录的继承权限；应用文件及私有组件需要防止普通用户替换管理员执行的代码。修复前备份原 ACL，修复失败尝试恢复；修复成功后仍通过原来的目录检查才开始文件事务。静默安装不代替用户授权修改共享目录。升级失败且文件完整保留或回滚成功时恢复普通权限旧程序，回滚失败时不自动启动。`scripts/verify-windows-directory.ps1` 覆盖正常目录、不可修复、拒绝、修复失败、复查失败与成功后的再次检查。

macOS 在后台只读挂载 DMG，不打开 Finder。安装模块校验 bundle ID、清单版本、代码签名及已签名安装的 Team ID，将完整应用复制到原安装目录旁的独立暂存目录，再次校验后启动独立助手。助手确认就绪后才让主程序正常退出；以 PID 和进程启动时间等待旧进程结束，20 秒超时则停止替换。旧 bundle 重命名为备份，再将新 bundle 放到原路径；替换或 `open` 命令失败时尝试恢复旧 bundle。新应用通过 LaunchServices 打开，原路径、自启设置、用户配置和历史不变。准备失败不退出旧程序；启动请求成功不等于应用不会稍后崩溃，不以此宣称覆盖所有运行故障。若恢复失败，错误中保留备份路径供恢复。

新安装包也会识别已有的安装目录及旧产品名：旧客户端没有传入 `/UPDATE` 时，首次升级到新安装包就能跳过目录、组件和完成页。全新安装仍保留原来的安装向导。升级需要替换 Program Files 内文件及更新采集助手计划任务，系统管理员授权提示仍然必要。

如需自建更新服务，可在**构建前**设置 `TRAMOING_UPDATE_URL`，将静态 JSON 地址写入程序；运行时同名环境变量优先于构建配置，构建配置优先于默认 GitHub 地址。显式空值禁用更新源，手动检查会显示“未配置更新源”。

更新清单、安装包及下载重定向必须使用无凭据的 HTTPS。HTTP 本地服务器仅供单元测试，运行时覆盖地址也必须使用 HTTPS。

自建服务的 Windows 清单生成示例（替换为维护者自己的 HTTPS 下载地址）：

```powershell
powershell -ExecutionPolicy Bypass -File packaging\update\make-manifest.ps1 `
  -BaseUrl 'https://example.com/releases/v0.1.3' -Notes '发布说明'
```

脚本计算安装包的 SHA-256 和文件大小，生成 `dist/latest.json`。客户端支持的平台键为 `windows-x86_64`、`windows-aarch64`、`macos-aarch64`、`macos-x86_64`；脚本默认生成 Windows x64 条目，使用 `-Architecture arm64` 时读取 ARM64 安装包并生成 `windows-aarch64` 条目。该脚本每次生成单个 Windows 架构的清单，多架构发布使用上面的自动发布流程，或按同一格式合并条目：

```json
{
  "version": "0.1.3",
  "notes": "发布说明",
  "homepage": "https://example.com/releases",
  "platforms": {
    "windows-x86_64": {
      "url": "https://example.com/releases/Tramoing-0.1.3-windows-x64-setup.exe",
      "sha256": "由脚本生成的64位十六进制摘要",
      "size": 123456
    }
  }
}
```

使用可信 HTTPS 服务托管清单和安装包；SHA-256 用于校验文件完整性，不能代替来源认证。macOS 已安装应用支持确认后自动替换 `.app`；开发时的裸二进制、磁盘映像中运行的副本或无写权限的目录会提示先完成安装或通过 Finder 手动更新。

## 提交改动

一个 Pull Request 聚焦一个问题，说明复现方式、修改后的行为和实际运行的检查。涉及平台功能时区分单元测试、编译检查与真机验证；平台限制应同步写入故障排查文档。不要提交本机数据库、诊断日志、临时截图、凭证或构建输出。

温度回归：`cargo test -p tm-macos temperature -- --include-ignored --nocapture` 可读取真实 AppleSMC（只读）。检查 CPU/GPU 使用率旁的 °C、独立“显示温度”开关和重启保留、无传感器时的 `--°C`、Windows 96–192 DPI 温度列。

## Windows 温度组件按需安装

Windows CPU 内置采集由 `sensors/Tramoing.Sensors` 实现，固定 LibreHardwareMonitor 0.9.6，NuGet 传递依赖与完整性记录在 `packages.lock.json`。组件构建需要 .NET 10 SDK，使用 `--self-contained false` 发布 Windows x64 程序、硬件库及其依赖，不附带 .NET 运行时。版本和协议号集中在 `sensors/component.json`，独立于主程序版本。执行 `dotnet run --project sensors/Tramoing.Sensors.Tests -c Release`、`packaging/windows/build-sensors.ps1 -Architecture x64` 和 `scripts/verify-windows-sensors.ps1 -Architecture x64` 验证；`-DotNet` 可指定 SDK 可执行文件。开发版助手旁也需要可用的 `sensors/` 子目录及兼容运行时。

`packaging/windows/package-sensors.ps1` 生成 `dist/Tramoing-Sensors-<version>-windows-x64-setup.exe`、对应 `.sha256` 和 `dist/sensors-component.json`。完整 `build.ps1` 在 Rust 编译前准备组件，并通过 `TRAMOING_SENSOR_COMPONENT_MANIFEST` 将生成清单嵌入主程序。清单固定组件架构、版本、协议、文件大小、SHA-256 和下载来源；组件源文件或发布输入变化时必须更新组件版本，已经发布的同版本文件不能被覆盖。独立组件发布不标记为主程序 latest，避免影响原有更新入口。

打开设置中的温度区域只执行本机检查，不触发联网。点击“下载所需组件”后才开始下载，下载全部校验完成后点击“安装并启用”。检测会分别检查组件兼容性、.NET 运行时种类/架构/版本以及 PawnIO 状态；已有可用组件或依赖直接复用。检查系统 .NET 时，只认宿主实际选择的最高版本 `hostfxr` 目录，且兼容的框架目录必须包含 `Microsoft.NETCore.App.deps.json`。旧版 self-contained 组件在兼容时继续使用，不为了迁移而强制重装 .NET。

依赖来源顺序是：已安装且兼容的依赖 → 本地完整校验通过的缓存 → 清单锁定的官方 HTTPS 地址 → 独立依赖 Release 的固定附件地址。第三方安装器保留原始签名，官方源和备用源必须通过同一预期大小及 SHA-256，安装前另核验所需的发布者签名。`static/dependencies/manifest.json` 保留版本、来源和校验信息，安装器不进入 Git 历史。默认开发缓存是 `target/dependency-cache/`，原先保存在 `static/dependencies/` 的安装器也可作为被忽略的本地缓存继续保留。

`python3 scripts/verify-static-dependencies.py` 默认只验证清单，不要求本地存在安装器。添加 `--download --dependency all` 会从固定官方地址下载并验证大小、SHA-256 及清单中可用的官方 SHA-512；`--verify-cache` 只验证已有文件。`--dependency` 可选 `all`、`dotnet` 或 `pawnio`，`--cache-dir` 可指定缓存目录。

首次发布兜底文件时，先将代码推到 `kkltgood/tramoing` 的默认 `main` 分支（本地远程名 `opensource`），再打开 GitHub **Actions → Publish dependency backups → Run workflow**，选择要发布的依赖。`.github/workflows/dependency-releases.yml` 只接受手动触发，在 Windows runner 上下载官方文件并核验哈希和 Authenticode 签名，再创建草稿、上传附件和校验文件、发布。标签分别为 `deps-dotnet-10.0.15`、`deps-pawnio-2.2.0` 等，设置 `make_latest=false`，不会替代软件的 latest，也不会触发监听 `v*` 的软件打包流程。普通主程序更新不重复发布依赖。

已发布的依赖版本只校验复用，不能覆盖为其他内容；草稿上传中断可重试。更新依赖时修改可信清单并发布新的依赖版本，保留仍被已发布客户端引用的旧 Release。备用附件只有发布后才可用，提交清单或保留本地文件不等于上线。GitHub 备用和 PawnIO 官方源使用同一托管服务，无法解决 GitHub 整体不可达；无论来源如何变化都必须保持同一文件校验值。

组件下载缓存位于数据目录的 `components/`。重启或在设置中重新检查时，程序会在本地重新校验缓存。全部所需安装包通过校验后可直接安装，部分下载会显示已保存的进度，点击继续后才联网。主源连续无进展时会切换备用源。跨镜像续传保留与 SHA-256 绑定的片段，并清除原来源的 ETag。只有校验失败的文件实际包含先前保留的片段时，才从当前来源重下。若服务器忽略 `Range` 并返回了完整文件，校验失败后直接尝试下一来源，不重复下载同一份文件。所有来源失败后仍可重试。

开发机只有便携 .NET SDK 时，可用 `scripts/verify-windows-sensors.ps1 -DotNet <dotnet.exe 路径>` 验证 worker 握手。使用 `scripts/verify-component-dependencies.ps1 -ExpectMissingRuntime` 可验证缺少系统运行时的场景。

安装在专用提权流程中执行：下载保持普通权限，提权后重新校验输入，第三方官方安装器安装共享 .NET/PawnIO，独立温度安装器将私有组件写入受保护的应用目录。管理员采集助手继续只启动固定安装位置的组件，不接受用户指定的可执行路径。组件替换失败时保留或恢复旧组件；取消 UAC 后保留已校验缓存并允许重试。主程序升级必须保留现有 `sensors/`，不能先删除 worker 再因瘦身而不补回。卸载 Tramoing 清理安装目录中的私有组件和安装日志，保留共享 .NET/PawnIO；下载缓存与现有用户数据一样保留，可手动删除数据目录中的 `components/`。

ARM64 系统（包括运行 x64 模拟程序）不显示内置组件下载入口、不构建该 worker，也不安装 PawnIO；可用的 WDDM/WMI 温度来源保留。下载和安装状态独立于温度读数：文件就绪不代表硬件受支持，仍需以实际采样状态为准。

温度管道 `Tramoing-Temperature-<SID>-v1` 沿用网络控制的账户 ACL、远程连接拒绝、双端程序路径及助手提权验证，请求只有 Read 和重新检查固定组件的 Refresh，不能传入路径、参数或安装命令。助手在独立线程管理 worker，worker 先等待握手，再进入硬件库；Windows Job Object 确保助手终止时关闭子进程。协议是 4 字节长度加 UTF-8 JSON，worker 帧上限 8 KiB；采样约 2 秒，15 秒 watchdog、60 秒 worker 失败退避、20 秒 UI 请求租期。温度 IPC 请求期限为 1 秒，读取失败立即清空读数并在下一次性能采样重试（最短 1 秒），不沿用失效温度；服务端请求失败警告每 30 秒最多记录一条，并记录租约回收原因。关闭显示不会保留最后一次有效温度。仅开启 LHM 的 CPU 和 GPU 硬件组，不扫描主板 EC、磁盘，也不写入风扇控制。CPU 与 GPU 独立采样，GPU 查询异常不清除正常 CPU 读数；任一温度有效即可返回 ready，另一项仍保持空值。

Windows GPU 按 WDDM → 内置 LHM GPU → 可选 WMI 的顺序选择读数。WDDM 使用 D3DKMT_ADAPTER_PERFDATA（0.1°C 单位）；LHM 的 NVIDIA 路径使用 NVAPI，可补充旧系统/驱动没有 WDDM 温度的情形。CPU 或 GPU 仍缺少读数时，可选 WMI 桥在独立 PowerShell 进程查询已有 LHM/OHM，使用限长快照与 15 秒超时；内置 CPU 与内置 GPU/WDDM 已完整时停止 WMI。内置 GPU 与 CPU 共用现有的 Windows x64、管理员助手和 PawnIO 前置检查。ARM64 及在 ARM64 上模拟运行的 x64 程序不进入 LHM 的 CPUID 路径；当前内置 CPU 适配覆盖上游支持的 Intel/AMD，老 AMD Family 10h–16h 暂无适配，必须区分构建覆盖与传感器实机覆盖。

PawnIO 使用清单锁定的官方安装器与发布者 Authenticode 签名要求；构建和运行采集均不安装驱动。用户确认组件安装后才按需执行官方 `-install -silent`，跳过已经可用的兼容版本，识别 3010 重启状态，错误时保留其他功能并说明原因。已安装但驱动未就绪时应区分“需要重启/受策略限制”和“缺少下载文件”，避免反复下载安装。第三方说明和 NuGet 许可证随自有温度组件打包。

发布前按需安装回归须覆盖：纯净机器、已有兼容/不兼容 .NET、已有/过旧/不可用 PawnIO、旧 self-contained 组件升级保留、官方源失败转备用、备用未发布、跨镜像续传、错误哈希、暂停/重启、UAC 取消、组件替换失败恢复。发布前实机矩阵还应覆盖 Intel/AMD 台式机与笔记本、Windows 10/11 x64、Windows 11 ARM64、无驱动/旧驱动/驱动受策略限制、启停温度、助手被结束、硬件查询卡住、WMI 运行/退出与 GPU 驱动不支持。普通权限的 smoke test 只证明进程协议和权限状态，不代表真实温度读取成功。

## 应用连接详情开发与验证

公共连接类型在 `tm-core::connections`，采样接口提供 `Sampler::connections`。macOS 保留最近 nettop 帧并按 socket 原始所属应用过滤；Windows 的 `connections::for_app` 按需读取四种 OWNER_PID 表，独立于流量助手。详情请求由 `engine::connections` 节流并在切换应用、返回或隐藏时失效；查询在采样线程进行，界面不调用系统连接 API。新增界面位于 `app/connections_ui.rs`。

```sh
cargo test --workspace --locked
# macOS：本地回环 TCP/UDP，不访问外网
cargo test -p tm-macos --test native_runtime live_connection_details --locked -- --ignored --nocapture --test-threads=1
# Windows 真机：IPv4 / IPv6 TCP/UDP
cargo test -p tm-windows connections::tests::native_ --locked -- --ignored --nocapture --test-threads=1
```

隔离 debug 演示实例设置 `TM_CAPTURE_STATE=connections` 可预览连接列表，`connections-expanded` 可预览展开详情，`connections-duplicates` 复现四条连接共享一个本机地址，`connections-long` 验证长 IPv6 明细；配合 `TM_DATA_DIR`、`TM_CAPTURE_PPM` 和 `--mock --show` 保存界面截图。演示地址使用文档地址段，不读取真实连接。

`connections-help` 打开说明卡片并注入系统进程身份无法核验的提示，`connections-empty` 与 `connections-incomplete` 分别预览完整空态和采集不完整的空态，`connections-short` 验证单条连接不溢出时隐藏滚动条；可配合隔离目录中的 `settings.conf` 检查中英文和深浅主题。说明卡片中的进程数是全系统未核验 PID 数，不是目标应用缺失的连接数。

连接分组展开和收起共用 200 毫秒过渡，箭头、明细高度及透明度同步变化。截图时可额外设置 `TM_CAPTURE_REVEAL_PROGRESS=0.5` 固定在半展开状态，检查裁切和列对齐；该参数仅在隔离 debug 截图模式生效。
