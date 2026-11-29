# 导入与导出入口整合开发规划

**目标**　对当前 `v0.6.0` 中分散在顶栏（单规则「导入规则 / 导出规则」）和连接面板（整组「导出路由组 / 导入路由组」）的两套导入导出入口进行**体验与架构双合并**：顶栏收敛为唯一一对**「导入」「导出」**入口，底层对话弹窗从 4 个合并为 2 个，后端导入缓存与文件探测命令收敛为一套统一会话流程，同时保留「撤销上次组导入」与同方案「从其他规则导入」的清晰职责边界。

**基线版本**　基于 `v0.6.0`（已完成 [IMPORT_EXPORT_PLAN.md](IMPORT_EXPORT_PLAN.md) 与 [ROUTING_GROUP_EXCHANGE_PLAN.md](ROUTING_GROUP_EXCHANGE_PLAN.md)），目标演进版本为 `v0.7.0`。

---

## 一、现状检查与合并目标

### 当前 `v0.6.0` 代码库检查结论

对照现有 [index.html](index.html)、[src/main.ts](src/main.ts)、[src-tauri/src/lib.rs](src-tauri/src/lib.rs) 与 [src-tauri/capabilities/main.json](src-tauri/capabilities/main.json)，当前存在以下结构冗余与心智负担：

1. **双入口分散**：顶栏有「导入规则 / 导出规则」（`import-open` / `export-open`），「已连接 v2rayN」卡片下方又有「导出路由组 / 导入路由组」（`group-export-open` / `group-import-open`），用户很难第一时间分辨「导规则」和「导路由组」该点哪一个。
2. **四弹窗与重复流程**：界面维护了 `import-dialog`、`export-dialog`、`group-export-dialog`、`group-import-dialog` 四个独立弹窗，文件选择、错误提示与状态重置逻辑各写一套。
3. **后端双缓存与重复命令**：[lib.rs](src-tauri/src/lib.rs#L145-L248) 同时维护 `import_text` 与 `group_import` 两个 `Mutex<Option<...>>` 缓存，并暴露 `select_import_file`、`clear_import_text`、`select_routing_group_import`、`clear_routing_group_import` 两套平行命令。
4. **原生规则数组 JSON 格式重叠**：v2rayN 原生规则数组 JSON（`[...]`）既可以提取其中的个人域名，也可以作为完整路由组导入，目前拆在两个按钮里互相排斥。

### 合并目标

1. **顶栏统一入口**：顶栏合并为唯一一对按钮——**「导入」**与**「导出」**；移除连接面板中的「导出路由组」「导入路由组」按钮，让连接面板保持紧凑聚焦。
2. **保留职责清晰的辅助元素**：
   - 连接面板仅在 `groupCatalog?.canUndo` 为真时按需显示「撤销上次组导入」（`group-undo-open`）与组操作通知/错误提示（平时无多余按钮）。
   - 个人名单区域的「从其他规则导入」（`profile-import-open`）属于同方案内部跨规则复制，不涉及外部文件，保持原位不动。
3. **弹窗 4 合 2、缓存 2 合 1**：弹窗收敛为 `export-dialog` 与 `import-dialog` 两个统一对话框；后端收敛为单个 `CachedImportSession` 缓存与统一探测命令 `select_unified_import`。

---

## 二、统一导出设计（单入口 `export-dialog`）

### 1. 顶栏「导出」按钮启用规则

- 启用条件：`canExportPersonal || canReadGroups`。
  - `canExportPersonal`：已加载列表且不处于 `RoutingOnly` 或 `needsTargetSelection` 状态。
  - `canReadGroups`：已连接有效 v2rayN 目录（即使处于 `RoutingOnly` 或 `needsTargetSelection` 状态，只要连接了数据库依然可点击「导出」导出路由组）。

### 2. 弹窗内部「导出对象」分段切换

- **离线模式**（未连接 v2rayN）：隐藏「导出对象」切换器，直接显示「当前个人名单」导出面板。
- **已连接 v2rayN 模式**：弹窗顶部提供分段单选切换：**「当前个人名单」** vs **「v2rayN 路由组」**：
  - **默认选中逻辑**：正常可编辑状态默认选中「当前个人名单」；若当前处于 `RoutingOnly`（无唯一 GFW 方案）或 `needsTargetSelection`（待绑定目标规则），自动禁用「当前个人名单」并默认选中「v2rayN 路由组」。
  - **「当前个人名单」子面板**（复用现有逻辑）：
    - 4 种格式单选：标准名单 JSON、纯文本规则清单、sing-box 规则集、v2rayN 路由规则。
    - 若草稿存在未同步变更，显示「导出范围」单选（当前草稿 / 已同步名单）。
    - 显示条目摘要（总条数、精确匹配数、包含子域数）。
  - **「v2rayN 路由组」子面板**（复用现有逻辑，**懒加载**）：
    - 首次打开即选中「v2rayN 路由组」或从「当前个人名单」切换过来时，再异步调用 `list_routing_groups` 拉取全部分组目录（带加载态与错误重试态，避免仅导出个人名单时产生多余查库开销）。
    - 展示全部分组单选列表（含活动方案、已锁定、已停用、热重载托管中徽章）、格式切换（路由组完整包 JSON / v2rayN 原生规则数组 JSON）、出站分布统计、热重载自动内联展开提示、以及选中当前 GFW 组且有未同步草稿时的提醒。

---

## 三、统一导入设计（单入口 `import-dialog` + 智能格式分流）

### 1. 顶栏「导入」按钮启用规则

- 启用条件：`canImportPersonal || canImportGroup`。
  - 覆盖离线模式、正常已连接模式、待选择目标规则（`needsTargetSelection`）、仅管理路由组（`RoutingOnly`）等全部场景；仅当加载失败无源或忙碌时禁用。

### 2. 一次文件选择 + 5 种格式自动探测分流

点击顶栏「导入」后，调用后端统一命令 `select_unified_import`（弹出系统原生文件选择框，支持 `.json` 与 `.txt`），后端一次性读取字节（4 MB 上限、常规文件校验、UTF-8 去 BOM）并探测所属分类：

| 探测类型（`UnifiedImportKind`） | 包含格式 | 弹窗展示与可用性处理 |
| --- | --- | --- |
| **`PersonalOnly`**（单用途·个人名单） | 标准名单 JSON（`gfw-list-manager`）、sing-box 规则集（`version: 3`）、纯文本清单（`.txt`） | 直接进入「导入到当前个人名单草稿」子视图（含纯文本无前缀行匹配选项重预览、合并/替换草稿模式与预览）。若当前处于 `RoutingOnly`、`needsTargetSelection` 或只读导致无法编辑个人名单，直接给出明确中文原因并禁用提交，而非静默失败。 |
| **`GroupOnly`**（单用途·路由组完整包） | 路由组完整包 JSON（`gfw-list-manager-routing-group`） | 直接进入「导入为 v2rayN 路由组」子视图（新建分组 / 覆盖已有未锁定且非热重载分组）。若当前处于离线模式或数据库只读，清晰提示需先连接可写的 v2rayN 目录。 |
| **`DualV2rayn`**（双用途·v2rayN 原生规则数组 `[...]`） | v2rayN 导出的路由规则数组 JSON | 后端一次解析同时产出单规则预览（`list_v2rayn_rules`）与整组预览（`inspect_routing_group_bytes`），已连接 v2rayN 时一并返回 `GroupList`。弹窗顶部显示「导入目标」双选切换：**「导入为 v2rayN 路由组」** vs **「提取域名到当前个人名单」**，支持随时切换无需重选文件。 |

### 3. `DualV2rayn` 智能默认目标规则

当文件为 v2rayN 原生规则数组（`[...]`）时，按以下规则确定默认选中的导入目标：

1. **单侧可用时自动锁定**：
   - 离线模式（未连接 v2rayN）→ 仅可「提取域名到当前个人名单」（隐藏或禁用路由组目标）。
   - `RoutingOnly`、`needsTargetSelection` 或个人名单只读且库可写 → 仅可「导入为 v2rayN 路由组」。
2. **双侧皆可用时的智能默认**（用户仍可手动切换）：
   - **默认选中「提取域名到当前个人名单」**：仅当规则数组包含 **1 条**规则、该规则出站为 `proxy`、且至少包含 1 条可提取个人域名，同时**不含** `geosite:gfw` / `direct` / `block` / 非域名条件（高度符合本工具单规则导出产物特征）。
   - **默认选中「导入为 v2rayN 路由组」**：其余所有情况（例如包含多条规则、包含 `direct` / `block` / `geosite:gfw`、或包含端口/IP/进程等整组规则）。

### 4. 同方案「从其他规则导入」的复用

- 页面内的「从其他规则导入」（`profile-import-open`）继续复用 `import-dialog` 的单规则子视图：隐藏外部文件头、导入目标切换器与纯文本选项，只保留同方案规则勾选与预览逻辑。

---

## 四、后端整合与 IPC 精简设计

### 1. 统一缓存会话 `CachedImportSession`

在 [lib.rs](src-tauri/src/lib.rs) 中将原本独立的 `import_text` 与 `group_import` 合并为单个受互斥锁保护的 `import_session: Mutex<Option<CachedImportSession>>`：

```rust
struct CachedImportSession {
    token: Uuid,
    file_name: String,
    bytes: Arc<[u8]>,
    connected_folder: Option<PathBuf>,
    groups_revision: Option<String>,
}
```

- 每次通过 `select_unified_import` 打开新文件即覆盖旧会话，自动释放旧缓存。
- `repreview_import_text` 从 `import_session` 读取 `bytes` 重算纯文本预览；`import_routing_group` 从 `import_session` 读取 `bytes` 并校验 `connected_folder` 与 `groups_revision` 未漂移后执行事务写入，成功后清理会话。
- 关闭弹窗时前端统一调用 `clear_import_session(cache_token)`。

### 2. 统一探测返回结构 `UnifiedImportFile`

```rust
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UnifiedImportFile {
    file_name: String,
    cache_token: Option<Uuid>, // 仅纯文本含无前缀行或具备组导入能力时下发
    kind: UnifiedImportKind,   // PersonalOnly | GroupOnly | DualV2rayn
    default_target: ImportTargetKind, // Personal | Group
    personal: Option<ImportInspection>,
    group: Option<GroupImportInspection>,
    catalog: Option<GroupList>,
    group_error: Option<String>, // 连接目录下读取组目录失败时的提示（不阻断单规则提取）
}
```

### 3. Tauri 命令与权限收敛

| 类别 | 命令变化 | 说明 |
| --- | --- | --- |
| **新增/统一命令** | `select_unified_import`、`clear_import_session` | 统一文件选择、格式自动探测与缓存生命周期清理。 |
| **保留并复用统一会话** | `repreview_import_text`、`import_routing_group` | 改为读取 `AppState.import_session`，逻辑更简洁。 |
| **移除冗余命令** | `select_import_file`、`clear_import_text`、`select_routing_group_import`、`clear_routing_group_import` | 同步从 [lib.rs](src-tauri/src/lib.rs) 和 [capabilities/main.json](src-tauri/capabilities/main.json) 清理，保持最小权限面。 |
| **保持不变的命令** | `export_entries`、`list_routing_groups`、`export_routing_group`、`undo_routing_group_import`、`list_profile_import_rules` | 继续由统一弹窗或页面按钮调用。 |

---

## 五、模块与文件改动清单

| 文件路径 | 核心职责与具体改动 |
| --- | --- |
| [src-tauri/src/exchange.rs](src-tauri/src/exchange.rs) | 抽取/复用底层字节探测辅助，避免 `DualV2rayn` 场景重复解析或与 [group_exchange.rs](src-tauri/src/group_exchange.rs) 各自维护一套报错；保持单格式校验错误清晰。 |
| [src-tauri/src/group_exchange.rs](src-tauri/src/group_exchange.rs) | 配合统一探测提供无重复 IO 的规则数组/完整包探测入口；补充识别 `gfw-list-manager` 单规则标准包以便在极端场景给出清晰说明。 |
| [src-tauri/src/lib.rs](src-tauri/src/lib.rs) | 用 `import_session` 替换 `import_text` 与 `group_import`；实现 `select_unified_import`、`clear_import_session` 及 `default_target` 判定函数；迁移 `repreview_import_text` 与 `import_routing_group`；移除 4 个冗余旧命令并补充对应单元测试（含 `DualV2rayn` 默认目标、会话过期与目录变更冲突用例）。 |
| [src-tauri/capabilities/main.json](src-tauri/capabilities/main.json) | 替换为 `allow-select-unified-import` 与 `allow-clear-import-session`，移除已删除命令权限。 |
| [index.html](index.html) | 顶栏按钮文本简化为「导入」「导出」；移除连接面板中的「导出路由组」「导入路由组」按钮（保留 `group-undo-open`、`group-error`、`group-notice`）；将 `group-export-dialog` 与 `group-import-dialog` 合并入统一的 `export-dialog` 与 `import-dialog`（各自包含分段切换器与对应子面板）。 |
| [src/main.ts](src/main.ts) & [src/styles.css](src/styles.css) | 重构导入/导出状态机为统一的 `exportDialog` 与 `importDialog` 控制器；实现导出弹窗内「个人名单 / 路由组」切换与路由组懒加载；实现导入弹窗内 `DualV2rayn` 目标切换、不可用目标提示与单/组预览无缝联动；更新 `syncControls` 权限控制与分段切换器样式。 |
| [src/test/draft.test.mjs](src/test/draft.test.mjs) & [README.md](README.md) | 为统一导出对象默认选中、双用途导入目标可用性及切换逻辑补充前端单测；同步更新 `README.md` 中的界面操作说明。 |

---

## 六、分阶段实施计划与验收清单

### 阶段 1：后端统一探测与会话缓存收敛

- [x] 在 [lib.rs](src-tauri/src/lib.rs) 实现 `CachedImportSession`、`UnifiedImportFile` 与 `select_unified_import` / `clear_import_session`，合并 `import_text` 与 `group_import` 双缓存。
- [x] 实现并单测 `DualV2rayn` 智能默认目标判定（单条纯代理规则 → `Personal`；多规则或含 `direct`/`block`/`geosite:gfw` → `Group`），以及弹窗期间切换连接目录的冲突检测。
- [x] 更新 [capabilities/main.json](src-tauri/capabilities/main.json) 清理旧权限并注册新命令权限。

### 阶段 2：前端统一弹窗与交互重构

- [x] 精简 [index.html](index.html) 移除连接面板冗余的「导出路由组 / 导入路由组」按钮与独立弹窗，合并为统一的 `export-dialog` 与 `import-dialog`，并将顶栏文案更新为「导入」「导出」。
- [x] 在 [src/main.ts](src/main.ts) 与 [src/styles.css](src/styles.css) 完成导出弹窗分段切换 + 懒加载，以及导入弹窗 3 种探测结果的自动分流与 `DualV2rayn` 目标切换。
- [x] 在 [src/test/draft.test.mjs](src/test/draft.test.mjs) 补充统一导入/导出状态判定纯函数单元测试。

### 阶段 3：全场景测试与实机验收

- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml`、`npm test`、`npm run build`，确保编译与全部测试通过。
- [x] 通过浏览器模拟 IPC 覆盖 6 类核心场景：
  1. **离线模式**：点击「导出」直接导出个人名单；点击「导入」选择单规则文件或原生 `[...]` 文件仅走提取域名；选择路由组完整包给出清晰不可用引导。
  2. **正常已连接模式（含热重载与直写）**：顶栏「导出」可在「当前个人名单」和「v2rayN 路由组」之间切换；「导入」同一份 v2rayN 原生 `[...]` 文件可在「导入为路由组」和「提取域名到草稿」之间自由切换。
  3. **`needsTargetSelection`（待选择目标规则）**：顶栏「导出」「导入」仍可用，默认/仅开放路由组操作，个人名单操作给出明确提示。
  4. **`RoutingOnly`（无唯一 GFW 方案）**：顶栏「导出」「导入」可直接完成路由组导出与导入，且导入新建含 `geosite:gfw` 的分组后界面自动识别并激活个人名单编辑区。
  5. **撤销上次组导入**：组导入成功后连接面板正确按需出现「撤销上次组导入」，撤销后干净隐藏。
  6. **同方案「从其他规则导入」**：继续正常复用单规则导入视图，不受合并影响。

- [x] Windows 实机验证顶栏统一入口、打开原生规则数组、在同一弹窗切换导入目标，并通过原生保存对话框导出 9 条规则的完整包。
- [x] 在 Windows 原生窗口逐一复测全部 6 类核心场景，补测只读导入。

### 阶段 4：文档与 `v0.7.0` 发布构建

- [x] 更新 [README.md](README.md) 使用说明，将 [package.json](package.json)、[Cargo.toml](src-tauri/Cargo.toml) 和 [tauri.conf.json](src-tauri/tauri.conf.json) 版本号更新为 `0.7.0`，构建 Windows x64 直运行 EXE 与 NSIS 安装包。

---

## 七、边界条件与风险防控

| 风险 / 边界场景 | 潜在问题 | 防控策略 |
| --- | --- | --- |
| **原生 `[...]` 规则数组双义冲突** | 同一份 `[...]` JSON 既可能是导出的单条个人规则，也可能是整组 v2rayN 方案，强行猜错会让用户找不到想要的模式。 | `DualV2rayn` 模式下后端同时解析双视图，界面显式提供「导入为路由组 / 提取域名到草稿」切换开关并给出智能默认值。 |
| **在不可用模式下选了不支持的文件** | 例如离线时选了路由组完整包，或 `RoutingOnly` 时选了纯文本域名清单。 | 不返回报错吞掉文件信息，而是在 `import-dialog` 内展示识别出的文件类型与不可用的具体中文原因（如「需先连接 v2rayN 目录」或「需先绑定目标规则」）。 |
| **打开文件选择框期间连接状态发生变化** | 原生对话框阻塞期间后台目录若被切换，后续点击「确认覆盖分组」可能改错数据库。 | `CachedImportSession` 绑定 `connected_folder` 与 `groups_revision`，导入提交时严格比对；不一致则报 `conflict` 要求重新打开。 |
| **反复切换导入弹窗导致旧 token 残留或误清** | 切走、取消或覆盖打开新文件时未释放或误清当前会话缓存。 | `select_unified_import` 覆盖旧会话；弹窗 `close` / `cancel` 时仅当 `token` 匹配才执行 `clear_import_session`。 |
| **切换导出面板频繁重复请求数据库** | 每次在「当前个人名单」与「v2rayN 路由组」之间来回点选都重新读取 SQLite。 | 单次打开 `export-dialog` 期间按需懒加载一次 `list_routing_groups` 并缓存在弹窗会话中（仅遇 `conflict` 时提示刷新）。 |
| **合并 UI 时误删「撤销上次组导入」** | 撤销依赖后端 journal 状态，合并按钮后若没有入口，用户将无法撤回误覆盖的分组。 | 保留连接面板上的 `group-undo-open`（仅在 `canUndo` 时出现）与 `group-notice` / `group-error` 反馈区。 |


## 八、v0.7.0 实施记录

- 顶栏使用统一的「导入」和「导出」。已连接时可在弹窗内选择个人名单或 v2rayN 路由组。路由组导出列表在首次切到该面板时读取，每次弹窗会话复用同一份列表。
- 原生规则数组会生成个人域名和整组预览。若旧格式只能安全提取个人域名，保留该预览并显示整组不可用的原因。
- 文件预览以单一会话保存。关闭或重开会清理缓存，旧标识无法清除新会话。实际写入路由组前，检查当前连接目录和路由组修订版本。
- Windows 全量 Rust 测试通过 126 项，前端通过 17 项。无头 Chrome 覆盖离线、直写、热重载、待绑定、仅路由组、只读、路由组读取失败及未加载状态。隔离 SQLite 测试确认导入唯一 GFW 组后能恢复个人名单入口。原生验收读取了本机路由组，导出文件保存到临时目录，导入测试停在预览。

#### Windows 原生窗口复测（2026-11-29）

使用相同 v0.7.0 源码构建的独立 Tauri 测试程序，通过 Windows 文件和目录对话框实际操作。所有写入、覆盖和撤销均在临时 SQLite 测试库中执行。

| 场景 | 实测结果 |
| --- | --- |
| 离线 | 保存标准个人名单 JSON 并核对 1 条域名。原生数组只开放个人名单提取，预览得到 1 条精确匹配和 1 条包含子域的规则。选择完整包时提示先连接可写的 v2rayN 目录。 |
| 正常连接 | 直写与热重载均从个人名单切到路由组导出。同一份原生数组可切换整组导入和个人提取，直写模式实测了双向切换。热重载组显示托管标记和导出时展开个人域名的说明。 |
| 待绑定目标规则 | 导出默认选中路由组。原生数组仍可整组导入，纯文本导入明确提示先绑定目标规则。 |
| 仅路由组 | 保存完整包并核对其中 1 条直连规则。导入含 `geosite:gfw` 的完整包后，界面自动显示个人名单编辑区。纯文本导入提示先选中 GFW 方案。 |
| 撤销组导入 | 分别撤销新建 GFW 分组和覆盖已有直连分组。两次撤销后入口均隐藏，SQLite 路由记录分别与操作前一致。覆盖列表中的锁定分组不可选。 |
| 同方案从其他规则导入 | 直接显示同组来源，预览 1 条精确匹配域名，加入草稿后同步到测试库。核对被绑定规则及来源规则均含该域名。 |
| 只读补测 | 纯文本和路由组完整包均显示对应的只读提示，提交按钮禁用。 |

正式 v2rayN 的 SQLite 路由记录、名单管理器的连接设置及 v2rayN 进程与复测前一致。热重载项覆盖界面和导入导出流程。
