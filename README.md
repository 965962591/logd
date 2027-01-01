# logd

logd 是面向 Android logcat、相机 AE（自动曝光）调试和平台日志的桌面查看器。它支持在多个文件中搜索关键字、复用 TextAnalysisTool.NET 的 `.tat` 过滤规则，并通过 ADB 实时采集日志。大文件引擎按 50 GB 级日志设计，桌面界面和 JSON 命令行共用同一套索引和匹配逻辑。

## 下载与运行

| 平台 | 发布产物 | 启动方式 |
| --- | --- | --- |
| Windows x64 | `logd.exe`、MSI、便携 ZIP | 双击下载或解压得到的 `logd.exe`，或安装 MSI 后启动 |
| macOS | DMG、便携 ZIP | 挂载 DMG 后将 `logd.app` 拖入「应用程序」，或在 ZIP 解压目录中运行 `./logd` |

下载地址见 [GitHub Releases](https://github.com/965962591/logd/releases)。

1. 从「文件 → 打开」选择日志，或把文件直接拖入窗口。每个日志在独立标签页中打开。
2. 将仓库中的 `tat/ae_log.tat` 拖入窗口即可载入 AE 过滤规则。应用支持 `.tat` 导入和 `.logd` 配置读写，从 `.tat` 导入的规则默认保存为同名 `.logd`。
3. 在标题栏输入 `tag:AeAlgo & level=I` 后回车，跨已打开文件搜索。`&` 表示 AND，`|` 表示 OR。点击搜索结果可跳回原始文件行。
4. 要采集实时日志，在 Android 设备上启用 USB 调试，连接电脑并授权 ADB，然后点击标题栏的采集按钮。每台已授权设备的日志写入独立文件，位于程序目录下的 `cache/logs/`。

## 功能

| 功能 | 操作与结果 |
| --- | --- |
| 大文件阅读 | 多标签、按原始行号跳转、标记和复制。可手动切换编码，文件增长后可刷新。 |
| 临时搜索 | 支持关键字、模糊搜索、字段联想和时间范围。结果按文件分组，可逐条导航。 |
| 持久过滤 | 支持包含和排除、正则、大小写设置、当前文件或所有文件作用域，以及关键字和整行高亮。可切换到仅显示过滤结果并导出命中日志。 |
| 过滤器分组 | 拖动分组标题可调整整个分组的显示顺序，插入线标出落点。顺序保存在本机，不修改过滤配置或高亮优先级。 |
| 正则表格与图表 | 用命名捕获组提取列，可限定原始行号范围、绘制折线图或柱状图，并导出 CSV。 |
| 日志模板 | 从「视图 → 日志模板」打开并分析当前文件。将正文结构相同、数值不同的日志合并，按次数显示重复模板。右键模板 →「查看全部命中」，按原始行号分页查看；点击命中或用「上一条／下一条」跳到主日志。 |
| 桌面设置 | 点击标题栏「设置」，可切换语言和模糊搜索、分别选择浅色和深色主题，或查看版本和检查更新。主题模式可固定浅色、固定深色或跟随系统。索引缓存、最近文件和布局存在程序目录的 `cache/` 下。 |

正则过滤器可在「高亮范围」选择「匹配内数值」，无需在表达式里写捕获括号。例如使用 `CWV/CWR/CWS:\d+/\d+/\d+`，输入 `1,3` 或 `1 3`，即可高亮每段匹配内的第一和第三个数值。序号从 1 开始，数值不足时跳过对应序号，过滤、计数和导航仍以完整正则为准。要精确选择非数值片段，仍可使用「捕获组」。

## 命令行

发布版 `logd` 同时提供 CLI。`info` 和 `config` 输出 JSON，`read`、`query`、`filter`、`suggest` 默认每行输出一个 JSON 对象（JSONL）。行号从 `1` 开始。Windows 下可在 PowerShell 中用管道接收 GUI 子系统程序的输出。

```powershell
.\logd.exe --help | Out-String
.\logd.exe info .\ae.log | ConvertFrom-Json
.\logd.exe query .\ae.log 'level=I and tag:AeAlgo' --max-lines 20 | Out-String
.\logd.exe filter .\ae.log .\tat\ae_log.tat --max-lines 20 | Out-String
```

macOS 使用便携 ZIP 中的 `./logd`，或直接调用应用包中的 `logd.app/Contents/MacOS/logd`。完整命令与参数见 [CLI 文档](doc/CLI.md)。

## 架构与项目结构

两个 crate 位于同一个 Cargo workspace。`logd` 负责原生桌面窗口、用户交互与平台集成，`logd-core` 提供可独立测试的日志引擎。发布版 CLI 入口编译进 `logd`，实现放在 `logd-core/src/bin/logd-core.rs`，与桌面端共用引擎 API。

```text
.
├── Cargo.toml / Cargo.lock        # Workspace 配置、构建 profile 和依赖锁文件
├── crates/
│   ├── logd-core/
│   │   ├── src/                   # 文件映射、行索引、查询、筛选、视口算法和 CLI 实现
│   │   └── examples/gen_big_log.rs # 合成 logcat 日志生成器
│   └── logd/
│       ├── src/                   # GPUI 应用、日志视图、ADB 采集、设置和更新
│       ├── locales/               # 中英文翻译资源参考
│       └── themes/                # 内置主题
├── tat/                           # AE 过滤规则样例及兼容性测试夹具
├── resources/                     # 随程序嵌入的 Windows/macOS ADB 文件
├── public/                        # 应用图标和界面资源
├── doc/                           # 设计、进度、CLI 和发布文档
├── .github/workflows/release.yml   # 构建、打包和发布流程
└── tmp_layout_probe/              # 独立的布局实验工程
```

## 功能实现流程

### 大文件打开、索引与虚拟滚动

```mermaid
flowchart TD
    Open["打开或拖入日志"] --> Source["内存映射文件并识别编码"]
    Source --> Cache{"可复用完整行索引？"}
    Cache -->|是| View["显示标签页中的可见行"]
    Cache -->|否| Head["建立文件头索引"]
    Head --> View
    Head -->|尚未索引完整文件| Full["后台并行构建完整行索引"]
    Full --> Refresh["更新视口和已有搜索、筛选结果"]
    Refresh --> View
    Navigate["跳转到指定行或点击标记"] -->|按原始行号定位| View
```

稀疏索引每 1,024 行记录一个字节偏移。普通日志的完整索引按路径、大小和修改时间缓存。匹配启发式条件的无 BOM UTF-16LE 日志会分批转成临时 UTF-8 映射。视口用 `u64` 行号和行内像素偏移定位，可在筛选切换后保留点击的原始日志行。 [文件读取](crates/logd-core/src/source.rs) · [行索引](crates/logd-core/src/index.rs) · [视口计算](crates/logd-core/src/viewport.rs) · [文档状态](crates/logd-core/src/document.rs)

### 临时搜索、持久过滤与日志导出

```mermaid
flowchart TD
    Search["提交标题栏搜索"] --> Query["按文件编码编译查询表达式"]
    Config["导入配置或编辑过滤器"] --> Matcher["按作用域编译包含和排除规则"]
    Query --> SearchScan["后台扫描所有打开的文件"]
    Matcher --> FilterScan["后台扫描适用的文件"]
    SearchScan --> SearchHits["搜索命中行"]
    FilterScan --> FilterHits["过滤命中行和计数"]
    SearchHits --> Results["按文件分组显示搜索结果"]
    SearchHits --> View["更新日志高亮和过滤视图"]
    FilterHits --> View
    FilterHits -->|选择导出| File["按原始行号写入日志副本"]
    Config -->|选择保存| Save["写入 .logd 配置"]
```

查询引擎用 Aho–Corasick 合并字面量匹配，并按需计算字段和正则条件。临时搜索与配置过滤器各自保存命中结果，两路扫描都可取消旧任务。 [查询引擎](crates/logd-core/src/query.rs) · [并行扫描](crates/logd-core/src/scan.rs) · [桌面搜索与导出](crates/logd/src/log_view.rs)

### ADB 实时采集

```mermaid
flowchart TD
    Start["开始采集"] --> Devices["选择内置或自定义 ADB 并枚举已授权设备"]
    Devices -->|无已授权设备| Error["显示采集错误"]
    Devices -->|每台设备| File["创建独立的日志文件"]
    File --> Tab["打开设备对应的日志标签页"]
    File --> Logcat["启动 adb logcat -v threadtime"]
    Logcat --> Batch["通过有界队列汇集日志并批量追加"]
    Batch --> Refresh["检测文件增长并增量更新索引"]
    Tab --> Refresh
    Stop["停止采集"] --> Finish["终止采集子进程并写完剩余日志"]
```

实时日志沿用普通文件的阅读流程。文件仅追加时，视图复用已有索引并重扫变化的尾部。 [ADB 采集服务](crates/logd/src/live_log.rs) · [日志刷新](crates/logd/src/log_view.rs)

### 正则表格、图表与 CSV 导出

```mermaid
flowchart TD
    Input["获取当前日志和表格输入"] --> Pattern{"是否填写正则？"}
    Pattern -->|是| Scan["编译正则并行扫描指定行号范围"]
    Scan --> Columns["用捕获组生成列，保留匹配的原始行号"]
    Pattern -->|留空且以 JSON 对象或数组开头| Json["从 JSON 提取字段和记录"]
    Columns --> Table["更新表格"]
    Json --> Table
    Table -->|选择导出| Csv["按当前列名和数据写入 CSV"]
    Table -->|切换图表| Chart["复用当前的正则提取结果绘制图表"]
```

[表格提取](crates/logd/src/regex_table.rs) · [面板与 CSV 导出](crates/logd/src/ui/dock.rs)

例如，输入 `key=(?<key>\w+) value=(?<value>\S+)` 提取 `key=gain value=2.5`，填入原始行号范围 `1000-5000`（含两端），再切换到「图表」。可以更换 X/Y 列。折线按记录顺序等距显示，默认画第一个有有效数值的 `key`，也可输入其他 key；柱状图每条有效记录一根柱，重复 key 不合并。悬停可查看数值和原始行号。

折线超过 2,000 个有效点时保留首尾和分桶极值，柱状图超过 100 根时需缩小范围。非数字和空值不补零。绘图不重新扫描日志，不适用于无原始行号的 JSON 自动提取结果。

### 主题、语言与布局

```mermaid
flowchart TD
    Start["启动桌面程序"] --> Load["读取主题、布局与历史记录"]
    Start --> Language["读取已保存的语言；跟随系统时按 LOGD_LANG 或 LANG 选择"]
    Load --> View["建立 GPUI 窗口与停靠面板"]
    Language --> View
    Change["切换主题或调整停靠布局"] --> Apply["应用到当前窗口"]
    Apply --> Save["将主题或布局写入程序目录下的 cache"]
```

[桌面应用](crates/logd/src/app.rs) · [本地设置](crates/logd/src/settings.rs) · [语言选择](crates/logd/src/i18n.rs)

### CLI 命令分发

```mermaid
flowchart TD
    Args["logd 收到命令行参数"] --> Dispatch{"首参数是 CLI 命令或帮助？"}
    Dispatch -->|否| Desktop["启动桌面窗口并加载传入路径"]
    Dispatch -->|是| Command["解析子命令和选项"]
    Command -->|info / read / query / filter| Index["映射日志，建立行索引并执行操作"]
    Command -->|suggest| Suggest["对日志采样并生成字段联想"]
    Command -->|config| Config["读取 .tat 或 .logd 配置"]
    Index --> Output["向标准输出写入 JSON 或 JSONL"]
    Suggest --> Output
    Config --> Output
    Command -->|帮助| Help["打印帮助文本"]
```

[程序入口](crates/logd/src/main.rs) · [CLI 实现](crates/logd-core/src/bin/logd-core.rs)

## 从源码开发

### 构建环境

- 安装 rustup。本地和发布 CI 统一使用 `rust-toolchain.toml` 固定的 `nightly`；在仓库根目录直接执行 `cargo run -p logd`，无需设置全局默认工具链。项目仍使用 Rust 2021。
- Windows 使用 MSVC Rust 工具链，安装 Visual Studio Build Tools 的「使用 C++ 的桌面开发」和 Windows SDK。macOS 安装 Xcode Command Line Tools，可执行 `xcode-select --install`。
- UI 依赖来自 crates.io：[GPUI Kit](https://github.com/longbridge/gpui-kit) `1.0.0` 配套使用 [独立 GPUI 仓库](https://github.com/zed-industries/gpui) 发布的 `gpui` 和 `gpui_platform` `0.3.0`。以后只更新根 `Cargo.toml` 的 `gpui-kit` 版本，再用 `cargo check -p logd` 刷新 `Cargo.lock`；用 `cargo tree --locked -p logd -i gpui` 确认只有一套 GPUI 核心类型，不单独覆盖平台或组件包版本。

### 启动、测试与构建

在仓库根目录启动桌面程序。

```sh
cargo run --locked -p logd
```

以下命令生成小样本并在启动时载入日志和过滤规则。生成器的大小参数以 GiB 计，把 `0.001` 改为 `1` 可生成约 1 GiB 的日志用于性能测试。

```sh
cargo run --locked --release -p logd-core --example gen_big_log -- 0.001 target/ae-demo.log
cargo run --locked --release -p logd -- target/ae-demo.log tat/ae_log.tat
```

检查格式、运行测试和构建发布版，可使用以下命令。

```sh
cargo test --locked -p logd-core
cargo check --locked -p logd
cargo test --locked --workspace
cargo fmt --all -- --check
cargo build --locked --release -p logd
```

默认发布构建产物为 Windows 的 `target/release/logd.exe` 或 macOS 的 `target/release/logd`。测量大文件索引和查询性能时使用 `--release`，并记录文件大小、编码和冷缓存或热缓存条件。

| 环境变量 | 用途 |
| --- | --- |
| `LOGD_ADB_PATH` | 指向自定义 `adb` 可执行文件。默认使用程序内置的 ADB。 |
| `LOGD_LANG` | 指定启动语言，例如 `zh-CN` 或 `en-US`。 |
| `LOGD_NO_AUTOUPDATE` | 设定后跳过启动时的更新检查；仍可在「关于」里手动检查。 |

## 发布与维护

发布工作流校验 `v<版本号>` 标签和 workspace 版本，使用 `cargo-packager` 生成 Windows x64 MSI 与 macOS DMG，并上传与目标架构匹配的便携 ZIP。更新根 `Cargo.toml` 的 workspace 版本并同步 `Cargo.lock` 后即可按工作流发布。 [.github/workflows/release.yml](.github/workflows/release.yml)

- [设计方案](doc/PLAN.md)
- [开发进度与性能记录](doc/PROGRESS.md)
- [项目开发规则](.codex/rules/)
