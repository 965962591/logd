# 进度追踪

> 每次继续开发前先读这里，再读 `doc/PLAN.md`。完成一项就更新本文件。

最后更新：2026-12-18

## 当前状态

### 日志模板 Dock

- 「视图 → 日志模板」打开独立面板，默认放在主工作区底部的可拖拽分栏。手动分析当前文件，默认不受过滤规则影响，可勾选「仅分析过滤命中」。
- 解析标准 logcat 和带 `M` 开头十六进制序号的变体，按 Tag 和数值归一化后的正文合并，保留字段、状态和已识别的错误码。不引入 Python 或新依赖，未集成官方 Drain3 的通用相似度泛化。
- 可取消的后台扫描读到文件末尾。最多维护 4,096 个候选，候选满后继续扫描以保留高频项，必要时再扫一遍核准展示项的次数和原始行号。单次出现的项不展示，每个模板最多保留 3 个样例，超长行按最多 16 KiB 的前缀分析。任务绑定标签页、来源版本、编码和可选过滤快照；不会跨标签页提交结果。
- 验证：Windows x64 简中／英文界面均核对了模板归并与样例回跳；旧布局加载后，已将模板面板从底部拖到日志正文右侧并确认布局写入。141,904,000 字节、112,000 行的合成文件已覆盖首行至末行，取消后可重新分析；dev 优化构建本次约 1.53 秒（含 UI 轮询），进程峰值工作集约 299 MiB（含映射页）。未验证 50 GB release 或 macOS。

### 两条命中间展开与可反复切换的折叠区

- 「仅显示过滤」下先单击一条命中，再按住 Ctrl（macOS 也支持 Command）点击另一条，即可同时选中两条；也可按住修饰键点击两次。右键「展开两条选中结果之间的日志」后，中间已有的命中保留自己的高亮且不重复；区间上下各显示一条蓝线，可通过右键「收起已展开的日志区间」移除。
- Ctrl 选中的端点使用整行选中背景（行号和正文），展开后恢复过滤器配色；未选中的中间命中不受影响。Windows 已实测这三种显示状态。
- 从行号槽拖选连续多行，或从日志正文跨行拖选，可在行号栏或正文上右键「折叠所选日志」。折叠时保留首行和向下箭头；展开后保留向上箭头，可反复切换。在折叠区内右键也可再次折叠、展开或「取消折叠」。正文仍支持复制，单行选区仍可添加到过滤器。
- 折叠区的行号槽以上下两行显示原始起止行号，中间用红色竖线连接，整条折叠提示行使用淡红底色。仅折叠提示行占两倍行高，仍是一个可点击的日志行。Windows 已用 11893–12549 行的合成范围核对显示、右键展开和再次折叠；工作区 296 项测试通过。
- 展开和折叠只记录文件行区间及坐标前缀，不为每一行建表，不改变原始行号、命中数或导出结果。日志追加保留手动折叠，文件重写清除手动折叠。
- 验证：242 项核心测试、56 项应用测试通过。Windows 实测了单击加 Ctrl 点击选中两条、保留中间命中高亮，以及正文右键折叠、展开和取消；单行文字选区的复制和添加到过滤器不受影响。

### 2026-12-18 从日志选区添加过滤器与命中序号

- 日志正文选中单行文本后，可通过右键菜单「添加到过滤器」打开预填的过滤器编辑器。同一关键词已存在时弹窗提示，不创建重复项。短面板可滚动到保存按钮。
- 过滤器行尾默认显示「当前序号 / 总数」，点击数字可切换为只显示总数，不显示放大镜。用上下箭头定位后自动显示该条命中在当前文件中的 1-based 序号；未定位时显示破折号。序号按需在后台计算，不缓存每条命中。
- 验证：Windows x64 下 54 项测试通过。使用 3 条命中的合成日志验证选区预填、重复提示、滚动保存及 `1/3 → 2/3 → 3/3` 切换。

### 2026-12-18 标题栏搜索框折叠

- 搜索位于 ADB 抓取按钮左侧，折叠时只显示完整的放大镜 SVG；点击或按 `Ctrl/Cmd+F` 后，搜索框固定右缘、向左展开并聚焦。模糊搜索按钮只在展开态出现。清空关键词、空框失焦或按 Esc 时收起；有关键词时失焦不收起。历史下拉和查询逻辑保持不变。
- 验证：Windows x64 编译及 52 项测试通过。默认尺寸的英文窗口实测右缘和 ADB 按钮位置不变；最小宽度的中文窗口实测图标完整，展开不遮挡菜单。两个场景均通过展开聚焦、清空、失焦、快捷键和历史下拉验证。未运行 macOS 冒烟。

### 2026-12-18 迁移到 GPUI Kit 1.0

- UI 改由 crates.io 的 `gpui-kit 1.0.0` 统一引入核心、平台、组件和图标。`gpui` / `gpui_platform` 锁定为独立上游发布的 `0.3.0`；移除旧 Zed monorepo、Longbridge Git 镜像依赖。
- 适配 Kit 的异步窗口、Root 对话框、Dock 和滚轮接口；保留自绘标题栏和初始窗口尺寸逻辑。后续只更新根 `Cargo.toml` 的 Kit 版本，重解析锁文件并检查依赖树。
- GPUI `0.3.0` 的宏使用 `str::trim_prefix`，Rust `1.98.1` / `1.99.0` 报 `E0658`；按上游发布提交固定 Rust `1.100.0`，CI 与本地共用 `rust-toolchain.toml`。
- Windows x64 依赖树已确认只有一个生效的 GPUI 核心，且保留 `windows-manifest` feature。
- 验证：Rust `1.100.0` 下 Windows x64 的 `cargo check --offline --locked -p logd --tests` 通过；新锁文件下 `logd-core` 的 231 个单测通过。未运行 Windows GUI 冒烟或其他架构构建。

### 2026-12-02 无 BOM 的 UTF-16LE 日志搜索

- 文件加载层识别带 ASCII 首行的无 BOM UTF-16LE 日志，并分批转成临时 UTF-8 映射。遇到字节错位时在可识别的 CRLF 边界重新同步。
- Windows 核心回归测试 231 项通过。用原始日志逐行核对 `PDcoreFlow`，共命中 29,919 行，首个命中为第 10,368 行。
- 使用 `gen_big_log` 生成 1 GiB UTF-8 日志。Windows 热缓存下，核心打开并构建首屏索引约 95ms，全量索引约 67ms，字面量查询约 104ms。进程峰值工作集约 1,032 MiB（含映射页），峰值提交内存约 6.4 MiB。

### 2026-11-12：筛选与搜索变化时保留点击行

- 点击日志正文或行号后，按原始文件行号锁定该行；过滤器、搜索结果及显示模式变化时保留该行，并在滚动边界允许时保持屏幕位置。即使该行未命中，也只在主视图中额外保留，不计入真实命中数。
- 锁定行复用现有 `palette.selection` 整行高亮，并覆盖过滤器背景色；再次点击其他行会替换锁定目标。文本光标和选区也使用文件行号，避免筛选后对应到其他内容。
- 引擎以虚拟插入保留一行，不复制匹配数组；手动滚动仍可离开锁定行。
- 验证：`cargo test --workspace --locked` 通过（核心 230 项、UI 52 项）；`cargo check -p logd --locked` 和 `cargo build -p logd --locked` 通过。Windows 窗口实测通过：未命中行在仅筛选模式中保留、高亮持续、关闭过滤器恢复原位置、选中背景覆盖过滤器背景。用户已确认满足要求。
- 格式检查：本次修改的两个 Rust 文件通过 `rustfmt --check --edition 2021`；全仓库 `cargo fmt --all -- --check` 仍报告 `app.rs` 与 `settings.rs` 原有格式差异。

以下为原阶段交付记录：

**M0–M5 的代码全部写完并编译通过，101 个测试全绿。尚未做真机性能验收。**

```
cargo build --release --workspace     # 通过
cargo test --workspace                # 101 passed; 0 failed
```

| | 引擎 | UI | 验收 |
|---|---|---|---|
| M0 gpui 起窗口 | — | ✅ | ✅ 已跑起来过（crates.io 版），git 版编过但**未实跑** |
| M1 大文件 + 虚拟滚动 | ✅ | ✅ | ⬜ **待你验证** |
| M2 过滤 + 双高亮 + 仅筛选 | ✅ | ✅ | ⬜ |
| M3 多标签 + 拖拽 | — | ✅ | ⬜ |
| M4 `.tat` 读写 + 过滤器面板 | ✅ | ✅ | ⬜ |
| M5 索引缓存 + 编码 | ✅ | ✅ | ⬜ |

---

## 怎么跑

```bash
cd D:/tuning/tools/AE/logd

# 造测试日志（GB 数, 输出路径）。行的形态照抄真实 AE logcat，
# 并按 tat/ae_log.tat 的关键字掺入命中行，命中率约 1/12
cargo run --release -p logd-core --example gen_big_log -- 10 D:/tmp/big.log

# 启动。命令行可直接给路径：日志开标签页，.tat 当配置加载
./target/release/logd.exe D:/tmp/big.log tat/ae_log.tat
```

### 操作

| 操作 | 说明 |
|---|---|
| 拖入文件 | 日志 → 新标签页；`.tat` → 加载关键字配置 |
| 关键字框回车 | 在所有已导入文件中执行临时搜索（用 `|` 分隔关键词） |
| 跳转框回车 | 跳到指定行号（1-based，可带千分位逗号） |
| 日志正文点击 | 直接在点击位置显示光标；鼠标拖选限定在当前行 |
| `仅显示筛选` | 只列命中行，**行号槽仍显示原始文件行号** |
| `过滤器面板` | 每行：启用 / 包含-排除 / 字段-整行 / 正则 / 删除；前景色和背景色仅在编辑表单中设置 |
| 编码按钮 | UTF-8 ↔ GB18030 切换，会按新编码重建 matcher |
| `保存 .tat` 或 Ctrl+S | 写回加载来源；没有来源就写到当前日志同名 `.tat` |
| Ctrl+Tab / Ctrl+W | 切换 / 关闭标签页 |
| ↑↓ PageUp/Dn | 逐行 / 翻页；Ctrl+Home/End 到首尾 |
| Home/End ←→ | 横向滚动 |
| 滚轮 / 拖滚动条 | 纵向滚动；Shift+滚轮横向 |

---

## ⚠️ 两个大坑（都已解决，别再踩）

### 1. gh-proxy 镜像导致依赖图里有**两份 gpui**

症状：

```
error[E0308]: mismatched types
  expected `WindowOptions`, found `gpui::platform::WindowOptions`
note: there are multiple different versions of crate `gpui` in the dependency graph
```

原因：workspace 用了 `https://gh-proxy.org/https://github.com/zed-industries/zed`，
但 **gpui-component 自己的 manifest 里写死的是原始 github 地址**。
cargo 按 URL 字符串区分 source，两个地址 = 两套互不兼容的 gpui 类型。

修法：**zed 那两条必须用原始 github 地址**，和 gpui-component 内部声明对齐。
`gpui-component` 自己没人跟它抢，可以继续走镜像。见根 `Cargo.toml` 里的注释。

验证：`grep -c 'gh-proxy.*zed-industries' Cargo.lock` 必须是 **0**。

### 2. gpui 的 `Pixels` 是 f32，撑不住 5 亿行

5 亿行 × 18px = 9e9 px，f32 尾数 24 位，超过约 1.67e7 px（≈**93 万行**）滚动偏移
就丢精度、抖动、跳行。所以 `uniform_list` / `virtual_list` 在这个量级**都不能用**。

方案见 `crates/logd-core/src/viewport.rs`：位置存成 `(anchor_line: u64, pixel_offset: f32)`，
比例运算全走 f64，只在最后一步落像素。回归测试 `thumb_drag_round_trips_at_500m_lines`
和 `single_line_steps_are_exact_near_end` 专盯这个。

---

## 环境

- `cargo 1.96.0` / `rustc 1.96.0`，Windows 11
- gpui 走 zed git HEAD（rev `d7b9b38`），gpui-component git HEAD（rev `f517e74`）
- Windows 后端 = DirectX 11 + DirectWrite
- ⚠️ **git 依赖没锁 rev**，zed main 分支随时变。建议把上面两个 rev 写进 `Cargo.toml`
- 首次编译 gpui 全家桶约 40 分钟；之后改 logd 自己的代码约 10 秒

## 文件清单

### `crates/logd-core`（引擎，无 UI 依赖，98 测试）

| 文件 | 测试 | 职责 |
|---|---|---|
| `progress.rs` | — | 原子进度 + 取消信号 |
| `index.rs` | 8 | `LineIndex`/`ChunkIndex`；`build_head` 首屏、`build_full` 并行全量、`line_spans` 定位 |
| `source.rs` | 5 | `FileSource`：mmap + BOM/UTF-8/GB18030 探测 |
| `matcher.rs` | 14 | `FilterSpec`/`MatcherSet`；AC 多字面量 + RegexSet；`is_visible`/`analyze` |
| `scan.rs` | 7 | rayon 并行筛选，`ScanOutcome`，取消 |
| `viewport.rs` | 23 | **u64 精度滚动数学**，滑块位置/拖拽反算 |
| `render.rs` | 12 | **GB18030 span 坐标换算 + char 边界 + 超长行截断** |
| `document.rs` | 15 | 文件行号 ↔ 视图行号双坐标系、筛选视图、编码覆盖 |
| `tat.rs` | 9 | `.tat` 读写，含真实样本解析与往返 |
| `cache.rs` | 5 | 索引 sidecar 序列化 |
| `examples/gen_big_log.rs` | — | 造 N GB 合成 AE 日志 |

### `crates/logd`（UI，3 测试）

| 文件 | 职责 |
|---|---|
| `main.rs` | 入口，解析命令行路径 |
| `app.rs` | 根视图：标签栏 + 工具栏 + 过滤器面板 + 状态栏 + 拖放 + `.tat` 读写 |
| `log_view.rs` | 日志视口：自建滚动 + 自绘滚动条 + 行渲染 + 后台索引/筛选 |
| `theme.rs` | 配色与字号常量 |

## 关键设计决定

1. **workspace 双 crate**。引擎脱离 gpui 可单测——事实证明很值：gpui 还没拉下来时引擎就已经全绿，
   后来切 git 依赖重编也没影响引擎
2. **分块稀疏索引**，每 1024 行一个锚点。5 亿行索引只占 ~4MB
3. **块大小 64MiB**（非 `num_cpus` 等分）。50GB → 800 块，进度条平滑 + rayon 负载均衡
4. **AC 必须用 `find_overlapping_iter` + `MatchKind::Standard`**。非重叠 leftmost 会漏匹配
   （`abc`/`bcd` 在 `abcd` 中只命中前者），可见性算错。回归测试 `overlapping_patterns_all_reported`
5. **匹配跑原始字节，渲染用解码字符串**。GB18030 下两个坐标系不同，`render.rs` 负责换算；
   不换算高亮会错位，且 `StyledText` 对非 char 边界会 `debug_assert` 炸
6. **扩展属性用 `logd_mode` 不是 `logd:mode`**。无 namespace 声明的前缀是非法 XML，
   声明了又可能让 TAT.NET 的 XmlSerializer 报错
7. **`scan_all` 返回 `ScanOutcome` 枚举**。「没有任何过滤器」和「筛选出 0 行」必须区分，
   否则会误进空白的筛选视图
8. **`scan_gen` 代际号**。用户连续改过滤器时，旧扫描的结果必须丢弃
9. **过滤器全局共享，非活动标签页只打 dirty 标记**。否则改一次关键字要同时扫 4 个 50GB 文件
10. **编码存在 `Document` 而不是 `FileSource`**。后者在 `Arc` 里改不动
11. **不引入 `rfd`**。`.tat` 靠拖拽加载、Ctrl+S 保存，少一个依赖少一分离线风险
12. **不引入 `twox-hash`**。缓存文件名去重用内联 FNV-1a 就够

## 事实修正

- `tat/ae_log.tat` 是 **24 条**过滤器（`ae_log_rafe.tat` 24，`展锐ae.tat` 14），PLAN 早期写的 27 是数错了
- gpui **已在 crates.io 上**（0.2.2），原计划「必须挂 git rev」的判断过时；但按要求最终仍走 git HEAD
- `cache.rs` 提前到 M1 之前就做掉了（原计划 M5）

## 待验证 / 已知欠缺

**性能验收全部待做**（见 `doc/PLAN.md` 第 6 节的指标表）：
50GB 首屏 <0.5s、全量索引 <60s、缓存命中 <1s、RSS <300MB、60fps、全量筛选 <60s。

已知欠缺：

1. **git rev 未锁定** —— 最该先补的
2. **拖滚动条时鼠标移出视口会断开**。`on_mouse_move` 挂在视口 div 上，没做窗口级捕获
3. **筛选视图逐行定位**：命中行号是跳跃的，每行都要走一次锚点定位（最坏回扫 1024 行）。
   全部视图是一次定位后顺序扫，快得多。60 行 × 100KB = 6MB/帧，能跑但可以优化
4. **渐进筛选结果没做**。PLAN 2.5 说的「前缀连续块先出结果」还是等全部扫完才刷新
5. **超长行只截断，没有「展开本行」**
6. **GB18030 + 非 ASCII 正则**不保证正确（字面量没问题），UI 也没给提示
7. **LRU 锚点缓存暂缓**，等 profiling 说话
8. **原地截断 mmap 仍有风险**。追加增长已支持自动重映射和增量索引；轮转应使用 rename + 新建文件
9. 窗口大小 / 最近文件 / 上次 `.tat` **没做持久化**
