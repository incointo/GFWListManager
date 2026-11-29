# v2rayN 整组路由方案导入与导出开发规划

**目标**　在 `v0.5.0` 单条目标规则个人域名导入导出基础上，新增 **v2rayN 整组路由方案（`RoutingItem` 整行）的导入与导出**能力：支持枚举 `guiConfigs/guiNDB.db` 中的全部路由分组（如 `GFW名单代理`、`V4-绕过大陆(Whitelist)`、`V4-黑名单(Blacklist)`、`V4-全局(Global)` 等），将任意分组完整导出为可移植文件，或将路由组文件导入为新分组 / 覆盖已有未锁定分组，并保留完整的事务保护与撤销回滚能力。

**基线版本**　基于 `v0.5.0`（已完成 [IMPORT_EXPORT_PLAN.md](IMPORT_EXPORT_PLAN.md)），目标演进版本为 `v0.6.0`。

---

## 一、背景与边界定位

### 1. 与现有「导入规则 / 导出规则」的边界区分

| 维度 | `v0.5.0` 单规则个人域名导入/导出 | `v0.6.0` 整组路由方案导入/导出（本规划） |
| --- | --- | --- |
| **管理粒度** | 当前绑定目标规则内的个人代理域名（`full:` / `domain:`） | 整个 `RoutingItem` 路由分组（整份 `RuleSet` 及方案级策略） |
| **适用范围** | 仅限已绑定的一条 GFW 个人代理规则（含离线名单） | 数据库中**全部**路由分组（GFW、绕过大陆、黑名单、全局、自定义分组等） |
| **包含内容** | 仅规范化后的个人域名与匹配方式 | 组内全部规则（`proxy` / `direct` / `block`、`geosite:*`、`geoip:*`、IP、端口、网络、协议、进程、正则、禁用行、备注、先后顺序）及 `DomainStrategy` 等方案级字段 |
| **入口位置** | 顶栏「导入规则」「导出规则」 | 「已连接 v2rayN」面板内的「导入路由组」「导出路由组」（未连接 v2rayN 时隐藏或禁用） |

### 2. 核心目标

1. **完整枚举与便携导出**：突破目前仅识别唯一 GFW 方案的限制，列出数据库 `RoutingItem` 中的全部分组，支持导出任意选中分组。
2. **热重载组无损便携**：若导出的正是当前处于本工具 sing-box 热重载托管中的分组，导出前在内存中自动将 `personal-proxy.json` 内联展开回 `RuleSet`，确保跨设备导入后个人域名不丢失。
3. **安全事务写入与撤销**：导入写入通过 SQLite `BEGIN IMMEDIATE` 事务 + 组级别修订校验 + 快照备份执行，禁止覆盖锁定组或热重载托管中分组，并支持撤销最近一次组导入。

---

## 二、数据结构与文件格式规范

支持以下 **2 种 JSON 格式**，导入时自动探测识别：

### 1. 路由组完整包 JSON（默认首选，`.json`）

```json
{
  "format": "gfw-list-manager-routing-group",
  "schemaVersion": 1,
  "group": {
    "remarks": "GFW名单代理",
    "domainStrategy": "AsIs",
    "domainStrategy4Singbox": "prefer_ipv4",
    "url": "",
    "rules": [
      {
        "OutboundTag": "proxy",
        "Domain": ["geosite:gfw"],
        "Enabled": true,
        "RuleType": 0
      }
    ]
  }
}
```

- 顶层固定标识：`format: "gfw-list-manager-routing-group"`、`schemaVersion: 1`。
- `group` 字段规范：
  - `remarks`：分组名称（非空字符串，导入时可编辑）。
  - `domainStrategy` / `domainStrategy4Singbox` / `url`：可选方案级设置，按目标数据库 `RoutingItem` 实际存在的列动态写入。
  - `rules`：有序 JSON 对象数组，完整保留每条规则的原始字段（`Id`、`Type`、`Port`、`Network`、`InboundTag`、`OutboundTag`、`Ip`、`Domain`、`Protocol`、`Process`、`Enabled`、`Remarks`、`RuleType` 等）与先后顺序。

### 2. v2rayN 原生路由规则数组 JSON（兼容互通，`.json`）

- 结构为 `RuleSet` 原始 JSON 对象数组（`[...]`）。
- **导出用途**：直接供 v2rayN 原生界面「从文件导入规则」使用，实现与 v2rayN 自身导出/导入的无缝互通。
- **导入用途**：支持直接读取用户从 v2rayN 导出的整组规则数组 JSON，在弹窗中补充填写分组名称与默认域名策略后新建或覆盖分组。

### 3. 自动格式识别与防误操作

- **组导入探测**：
  - JSON 对象且 `format == "gfw-list-manager-routing-group"` → 识别为「路由组完整包 JSON」（校验 `schemaVersion == 1` 与 `group.rules` 数组）。
  - JSON 数组（`[...]`）且所有元素均为合法规则对象 → 识别为「v2rayN 原生规则数组 JSON」。
- **单规则入口防混淆提示**：在 [exchange.rs](src-tauri/src/exchange.rs) 中增加对 `gfw-list-manager-routing-group` 标记的识别，若用户在顶栏「导入规则」（单规则域名入口）误选了路由组完整包文件，返回明确中文提示并引导前往「已连接 v2rayN」面板的「导入路由组」。

### 4. 便携化与隐私 / 热重载处理规范

- **热重载组自动内联展开**：
  - 若导出目标正是当前已启用 sing-box 热重载托管的分组，导出渲染前在内存中只读加载对应的 `personal-proxy.json` 条目，并复用 [v2rayn_rules.rs](src-tauri/src/v2rayn_rules.rs) 的 `disable_hot_rule` 逻辑将个人域名还原为普通 `full:` / `domain:` 规则，**绝不修改本机数据库或本地规则集**。
- **剥离本机路径与实例状态**：
  - 导出时**绝不写入** `CustomRulesetPath4Singbox`、`CustomIcon` 等本机绝对路径或资源路径，防止本机目录隐私泄漏与跨设备路径失效。
  - 导出时不携带实例专属状态列（`Id`、`IsActive`、`Locked`、`Sort`、`Enabled`）；导入创建新分组时由后端生成新的 32 位 hex UUID 作为 `Id`，`Locked = 0`、`Enabled = 1`，并根据现有最大 `Sort` 值追加到末尾。

---

## 三、核心交互流程设计

### 1. UI 入口布局

- 在「已连接 v2rayN」面板的操作区（或方案信息条旁）提供**「导出路由组」**与**「导入路由组」**按钮；仅当已成功连接有效的 v2rayN 目录且数据库可读时启用，与顶栏针对单条规则域名的「导入规则 / 导出规则」职责清晰分离。

### 2. 导出路由组流程

1. 点击「导出路由组」→ 调用后端列出 `RoutingItem` 全部路由分组并打开 `group-export-dialog`。
2. 弹窗展示分组列表（按 `Sort` 与名称排序），每行清晰标注：
   - 分组名称（`Remarks`）与规则条数（`RuleNum`）；
   - 状态徽章：`活动方案`、`已锁定`、`已停用`、`热重载托管中`；
   - 若用户选中当前正在编辑的 GFW 组且主界面存在未同步草稿，弹窗给出提示：「组导出基于数据库已同步数据；若需包含当前草稿，请先点击同步」。
3. 选择导出格式：
   - **路由组完整包 JSON**（默认，含方案策略与全量规则）
   - **v2rayN 原生规则数组 JSON**（仅含规则数组，便于导入 v2rayN 原生界面）
4. 预览区实时显示：规则总数、出站分布统计（`proxy` / `direct` / `block` / 其他 / 已停用），以及「已自动内联热重载域名并剥离本机路径」提示（若适用）。
5. 点击「选择保存位置并导出」→ 弹出系统原生保存对话框（按清理非法字符后的分组名生成默认文件名，如 `GFW名单代理.json`）→ 复用 `exchange::write_export_file` 同目录原子写盘并在状态栏给出回执。

### 3. 导入路由组流程

1. 点击「导入路由组」→ 弹出系统原生文件选择框（`.json`，4 MB 体积上限、常规文件校验、UTF-8 去 BOM、规则数组及规则对象合法性校验、单组规则数上限保护）。
2. 后端解析并缓存文件内容与 `token`（绝不向前端暴露或接收任意路径），打开 `group-import-dialog` 展示导入预览：
   - 识别出的格式徽章（路由组完整包 / v2rayN 原生规则数组）与文件名；
   - 规则总数、出站分布（`proxy` / `direct` / `block` / 已停用行）与策略摘要。
3. 用户选择导入方式：
   - **新建分组（默认推荐）**：
     - 可编辑分组名称（原生规则数组默认取去扩展名后的文件名；若名称与现有组重复，自动建议 `名称（导入）` 避免混淆）；
     - 若文件为原生规则数组，提供 `DomainStrategy` 选择（默认 `AsIs`）；
     - 若数据库支持 `IsActive` 列，提供可选复选框「导入后设为活动分组」（默认不勾选；若数据库无 `IsActive` 列则隐藏并提示导入后可在 v2rayN 切换）。
   - **覆盖已有分组**：
     - 下拉列表列出数据库内全部分组，但**禁用「已锁定（`Locked = 1`）」及「正处于热重载托管中」的分组**并标注原因（需先在 v2rayN 解锁或在本应用切回直写规则）；
     - 选中目标后显示「覆盖前 X 条规则 → 覆盖后 Y 条规则」对比提示。
4. 点击确认导入 → 后端在 SQLite `BEGIN IMMEDIATE` 事务中校验 `groups_revision` 防并发篡改，写前在 `app_data/v2rayn-group-backups/` 保存原子回滚快照，随后按目标库实际列结构执行 `INSERT` 或 `UPDATE`（若勾选设为活动分组，则同事务内将同表其他行 `IsActive` 置 `0`、目标行置 `1`）。
5. 写入成功后：
   - 主界面自动重新调用 `load_list` 刷新连接与方案状态（若主界面存在未保存草稿且覆盖/切换了当前 GFW 组，按现有冲突机制保留草稿并提示重新核对）；
   - 若影响当前活动方案，提示在 v2rayN 点击「重启服务」/ 按 `F5` 或点击界面「重启 v2rayN」生效。

### 4. 撤销上次组导入

- 每次组导入成功后，在 `app_data/v2rayn-group-backups/` 记录最近一次组操作快照（区分「新建删除」与「覆盖还原」）。
- 界面提供「撤销上次组导入」入口（或操作后短时提示按钮），执行前在写事务内校验目标行指纹未发生外部修改：新建导入直接删除该新增行（若其已被设为唯一活动行则同步提示或恢复原活动行），覆盖导入则完整还原该行备份前的所有受控字段。

---

## 四、模块与文件改动清单

| 文件路径 | 核心职责与具体改动 |
| --- | --- |
| `src-tauri/src/v2rayn_group.rs`（新增） | 实现整组路由核心逻辑：`RoutingGroupSummary`、`RoutingGroupDetail`、`GroupExportFormat`、`GroupImportFormat`、`GroupImportInspection`、`GroupImportMode`（`Create` / `Overwrite`）、`list_routing_groups`、`export_routing_group`（含热重载内存内联展开与 Windows 文件名清理）、`inspect_routing_group_bytes`、`import_routing_group`（动态列探测 + 事务写入 + 备份）及 `undo_last_group_import`。 |
| [src-tauri/src/exchange.rs](src-tauri/src/exchange.rs) | 在 `inspect_json_object` 中识别 `gfw-list-manager-routing-group` 标记并返回引导至「导入路由组」的友好错误；公开复用 `MAX_IMPORT_BYTES` 与 `write_export_file`。 |
| [src-tauri/src/v2rayn_profile.rs](src-tauri/src/v2rayn_profile.rs) | 抽取或开放只读辅助能力供 `v2rayn_group.rs` 复用（如 `Installation` 目录发现、`RoutingItem` 表结构探针、活跃组 ID 读取与当前热重载状态检查）。 |
| [src-tauri/src/lib.rs](src-tauri/src/lib.rs) & [src-tauri/capabilities/main.json](src-tauri/capabilities/main.json) | 在 `AppState` 维护受互斥锁保护的 `group_import` 内存字节缓存（token 机制，防止任意文件读写）；新增命令 `list_routing_groups`、`export_routing_group`、`select_routing_group_import`、`import_routing_group`、`clear_routing_group_import`、`undo_routing_group_import` 及对应 capability 权限。 |
| [index.html](index.html)、[src/main.ts](src/main.ts)、[src/styles.css](src/styles.css) | 在连接面板添加「导出路由组」「导入路由组」入口；新增 `group-export-dialog` 与 `group-import-dialog` 弹窗；接入列表拉取、格式/出站统计预览、重名建议、锁定/热重载禁用提示、组导出草稿提醒、导入后自动刷新主快照与撤销控制。 |
| `src-tauri/tests/v2rayn_group.rs`（新增） & [src/test/draft.test.mjs](src/test/draft.test.mjs) | 新增 Rust 集成测试与前端纯函数测试（默认名去非法字符、重名自动后缀、状态徽章与分布统计等）。 |

---

## 五、分阶段实施计划与验收清单

### 阶段 1：后端路由组引擎（`v2rayn_group.rs`）

- [x] 抽取/复用 `RoutingItem` 表结构列探针与目录发现辅助，实现 `list_routing_groups` 枚举全部分组及 `groups_revision` 指纹计算。
- [x] 实现 `export_routing_group`：支持完整包 JSON 与原生规则数组 JSON 两种格式，自动内联展开热重载个人域名，剥离 `CustomRulesetPath4Singbox` / `CustomIcon` 等本机路径，安全清理导出文件名。
- [x] 实现 `inspect_routing_group_bytes` 与 `import_routing_group`：自动识别两种格式，校验规则数组合法性，支持事务化「新建分组」与「覆盖未锁定且非热重载分组」，并写入快照备份与实现 `undo_last_group_import`。
- [x] 在 [exchange.rs](src-tauri/src/exchange.rs) 补充路由组文件误入单规则入口时的引导错误提示。

### 阶段 2：Tauri IPC 命令与安全缓存接线

- [x] 在 [lib.rs](src-tauri/src/lib.rs) 添加 `list_routing_groups`、`export_routing_group`、`select_routing_group_import`、`import_routing_group`、`clear_routing_group_import`、`undo_routing_group_import` 命令，使用独立内存 `Uuid` token 缓存最近读取的组导入字节（关闭弹窗时清理）。
- [x] 更新 [capabilities/main.json](src-tauri/capabilities/main.json) 注册新增命令权限。

### 阶段 3：前端弹窗、交互与测试

- [x] 更新 [index.html](index.html) 与 [src/styles.css](src/styles.css)，增加连接面板的组导入/导出入口及 `group-export-dialog`、`group-import-dialog`。
- [x] 在 [src/main.ts](src/main.ts) 实现组导出（含草稿未同步提示与出站分布）、组导入（新建/覆盖模式、锁定与热重载保护、设为活动组选项、导入后刷新状态与撤销入口）。
- [x] 在 `src-tauri/tests/v2rayn_group.rs` 与 [src/test/draft.test.mjs](src/test/draft.test.mjs) 补充完整单测与集成测试。

### 阶段 4：全量测试、隔离验收与 `v0.6.0` 构建

- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml`、`npm test`、`npm run build`，确保全部编译与测试通过。
- [x] 用本机 v2rayN 7.25.6 的路由表制作隔离副本，枚举 7 组并生成 6 份文件。验证完整包及原生数组、热重载个人规则展开、禁止覆盖锁定组和热重载组，以及新建和覆盖后逐列撤销。
- [x] 原版 v2rayN 7.25.6 解析器读入导出规则。隔离的原版程序启动时读到导入并设为活动的分组，生成包含该组规则的 binConfigs/config.json，随后成功撤销。测试前后核对了正在使用的路由行、生成配置、进程和系统代理状态。
- [ ] 在原生可见窗口内手动切换分组并按 F5 的点击验收。
- [x] 将 [package.json](package.json)、[Cargo.toml](src-tauri/Cargo.toml) 和 [tauri.conf.json](src-tauri/tauri.conf.json) 版本号更新为 `0.6.0`，构建 Windows x64 直运行 EXE 与 NSIS 安装包。

---

## 六、边界条件与风险防控

| 风险 / 边界场景 | 潜在问题 | 防控策略 |
| --- | --- | --- |
| **导出正处于热重载托管中的分组** | 数据库内该行仅含 `geosite:personal-proxy` 占位符，直接导出到新设备后规则集路径不存在，个人域名会全部丢失。 | 导出前检测目标组是否处于本应用热重载托管，若是则在内存中只读加载 `personal-proxy.json` 内联展开回 `full:` / `domain:`，绝不改库。 |
| **覆盖已锁定（`Locked = 1`）或热重载托管中的分组** | 覆盖锁定组违背用户保护意图；覆盖热重载组会导致 `v2rayn-folder.json` 里的 `HotReload` 状态与数据库严重脱节。 | 后端与前端双重禁用对锁定组与热重载托管组的覆盖写入，明确提示先在 v2rayN 解锁或先切回直写规则。 |
| **导出携带本机路径或私有字段** | 导出 `CustomRulesetPath4Singbox`、`CustomIcon` 会泄漏本机用户名/目录结构，并在另一台电脑引发路径失效错误。 | 导出模型明确剔除本机路径列与实例状态列（`Id`、`IsActive`、`Locked`、`Sort`）。 |
| **分组名包含 Windows 非法文件名字符** | 例如分组名为 `A/B:C*` 时直接拼接为保存默认文件名会导致保存框异常。 | 清理 `\/:*?"<>|` 及控制字符与保留设备名后作为默认文件名建议。 |
| **导入时设为活动分组产生多个 `IsActive = 1`** | 若只更新新行而不清除原有活动标记，v2rayN 或本工具会报多活动方案冲突。 | 仅在表存在 `IsActive` 列时允许设为活动分组，且在同一写事务中先 `UPDATE RoutingItem SET IsActive = 0` 再设置目标行 `IsActive = 1`。 |
| **不同版本 v2rayN `RoutingItem` 列结构差异** | 老版本或特定版本可能缺少 `IsActive`、`DomainStrategy4Singbox`、`Url`、`CustomIcon` 等列。 | 写前通过 `PRAGMA table_info(RoutingItem)` 动态探测列存在性，按实际列构造 `INSERT` / `UPDATE` SQL。 |
| **导出的分组或规则文件被误放到单规则入口** | 用户可能在顶栏「导入规则」选择了整组导出文件，看到模糊报错不知所措。 | 在 [exchange.rs](src-tauri/src/exchange.rs) 显式识别 `gfw-list-manager-routing-group` 标记并提示前往「导入路由组」。 |
| **大文件或并发改库冲突** | 超过 4 MB 的畸形 JSON 或导入期间用户在 v2rayN 修改了数据库导致状态覆盖。 | 维持 `4 MB` 文件上限与规则对象结构校验；写前校验 `groups_revision` 并落盘原子备份，支持「撤销上次组导入」。 |


## 七、v0.6.0 实施记录

- 从连接面板管理整组路由。数据库没有唯一可选的 GFW 方案时，仍可导入、导出和撤销路由组。
- 完整包不携带组 ID、活动标记、锁定等实例状态或本机图标和映射路径。热重载组的个人域名只在导出数据中展开。规则本身的路径条件、备注及适用的远程更新地址按规则语义保留。
- 覆盖时保留目标组名称、组状态、位置和本地资源设置。文件中提供的方案策略可随完整包更新。仅导入原生规则数组且未指定策略时，保留已有策略。
- 对并发编辑进行修订校验。撤销核对目标组和活动状态，容忍 v2rayN 清理或添加无关的非活动组，并保留这些外部变化。覆盖内容完全一致时提示无变更，撤销确认显示待撤销的实际分组。
- Windows 全量验证通过 120 项 Rust 测试和 14 项前端测试。另在无头浏览器中验证组界面、草稿保留及旧版个人名单流程。
