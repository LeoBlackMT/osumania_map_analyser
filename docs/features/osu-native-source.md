# osu! 原生源（osu native source）

> 面向 AI 的技术文档。人类安装/使用说明见 [docs/shell-guide.md](../shell-guide.md)；多源整体架构、路由与传输层一句话概览见 [multi-source.md](multi-source.md)；壳侧帧契约（契约 v14）见 `desktop/docs/CONTRACT.md`；lazer 偏移表生成器的完整手册见 `tools/lazer-offsets-gen/README.md`。

## 1. 定位

`osu native` **不是第五个数据源**（评审记录 REJ-03 已明确否决"新增第五来源 `osu-native`"）：它是 **osu 源的第二套传输**——壳（`desktop/`）在进程内只读读取 osu!stable / osu!lazer 的内存，并在 `127.0.0.1:24062` 上提供一个 **tosu 兼容子集 origin**；页面的 osu 数据面（WS、`.osu`、背景图）原样指向它，页面代码与算法层零改动（DEC-01）。

三条边界（DEC-08 / DEC-03 / DEC-04）：

- **只承诺本插件消费的子集**：不承诺完整 tosu 兼容；不实现 tosu 的其它 overlay 面。
- **平台**：完整的原生 osu! 传输（24062）面向 Windows。Linux x86_64 的 osu!lazer 使用 tosu 传输，由壳的[判定读取器](lane-acc.md#2-数据链路)补充 LaneAcc 数据。
- **只读**：只声明 `ReadProcessMemory` / `VirtualQueryEx` / Toolhelp32；句柄权限恒为 `PROCESS_VM_READ | PROCESS_QUERY_INFORMATION`（`desktop/src/osu/win.rs:28`：`0x0010 | 0x0400`），无任何写/挂起/注入 API。dump 采集只存在于 dev-time 工具（§10），产品内不存在。

tosu 保留为兜底传输：读取器不健康、24062 未绑定、或操作者显式逃生时，壳下发 `mode:"tosu"`，页面回到自己设置里的 `wsEndpoint`，行为与无壳时逐字节相同（`desktop/src/server/osu_source.rs:95-112`）。

## 2. 架构

```
osu!stable (32 位)          osu!lazer (64 位)
      │ 只读内存（签名扫描）        │ 只读内存（偏移表驱动）
      └────────────┬───────────────┘
       desktop/src/osu/**：读取线程（250 ms 一拍）
         ├─ L0 锚点定址 → L1 结构校验 → L2 不变量 → L3 影子比对（仅开发期 MMA_OSU_COMPARE=1）
         └─ Snapshot → packet.rs → tosu v2 形状载荷
                   │
      desktop/src/server/osu_compat.rs：24062（tosu 兼容子集 origin）
         ├─ WS /websocket/v2（150 ms 推一帧）＋ WS /websocket/commands（黑洞）
         └─ GET /files/beatmap/{file,background}（全部带 ACAO）
                   │
      desktop/src/server/osu_source.rs → state 帧 sources.osu.osuTransport
                   │
      页面：shellState.applyShellState → appContext.applyOsuTransport → socket.setHost
```

## 3. 只读内存层（`desktop/src/osu/**`）

产品内没有"两个读取器"的抽象：**客户端按位数分派**（DEC-19），两者进程名逐字相同（`osu!.exe`），PE machine `0x014C`（i386/32 位）⇒ stable、`0x8664`（x86-64/64 位）⇒ lazer，其它 machine 一律报 reason、绝不猜（`desktop/src/osu/model.rs:116-127`；`desktop/src/osu/win.rs` 的候选按位数分桶，`desktop/src/osu/discovery.rs` 给出 `Decision::Attach{pid,client}`）。

### 3.1 stable：签名扫描 + 锚点台账

- **锚点台账**（唯一权威）在 `desktop/src/osu/patterns.rs`：`ANCHORS` 共 **7 枚**（`patterns.rs:177-185`）——`statusPtr`（`state.name`）、`baseAddr`（Beatmap 对象/身份字段）、`playTimeAddr`（`beatmap.time.live`）、`rulesetsAddr`（局内/结算 mods、hits）、`menuModsPtr`（`menu.mods`）、`getAudioLengthPtr`（`mp3Length`，best-effort）、`settingsClassAddr`（`folders.songs` 回退链，best-effort）。每枚记录 `pattern`（含 `??` 通配）/ 有符号 `offset` / `derivation`（可独立复核的推导）/ `verified_build`（`osu!.exe` MD5 `f845ef10bf97c3260b818fc02e73c196`）/ `evidence`（验证方法，不是文件路径）。
- **best-effort 与必需组分开**：`BEST_EFFORT_KEYS`（`patterns.rs:257`）缺席只降级对应字段；必需组缺席 ⇒ `AnchorTable::missing()`（`patterns.rs:267-283`）给出键名 ⇒ reason `signature-miss:<key>`。
- **扫描**：两种过滤器档位各扫一遍（`desktop/src/osu/mod.rs:49` 的 `FILTER_READY`：0 = 参考过滤器 RW/RWX、1 = 宽过滤器"任一可读已提交区"），每枚锚点只取首个命中，命中后施加位移并做候选自证（对齐、落区、解引用合理性；`mod.rs:267` 的 `anchor_proves_out`）。
- **读原语是 fail-closed**：单次 `ReadProcessMemory` 硬上限 1 MiB（`desktop/src/osu/win.rs:57` 的 `READ_CALL_MAX`），必须整段读满，短读（含 `ERROR_PARTIAL_COPY = 299`）一律当失败并按"对半缩小"重试（`win.rs:70` 的 `plan_shrink_sequence`），**绝不静默零填充**（零填充会把"读不到"伪装成"值是 0"）。
- **锚点缓存**（`desktop/src/osu/anchor_cache.rs`）：同一进程实例内的重复定址可复用地址，但必须**重新通过同一份验证**（签名复核 + 结构自证）；键 `(exe md5, 位数, module_base)` 一变即丢，绝不跨加载复用绝对地址（`patterns.rs:46-50`）。

### 3.2 lazer：偏移表驱动（不写死任何偏移）

lazer 是托管进程（osu! 每周级更新），**字段偏移只能从目标构建自己身上提取**，因此读取路径全部由表驱动（`desktop/src/osu/lazer/`，30 行门面 `lazer.rs` 仅做模块声明）：

- **结构常数**（来自我们自己的 P4 探针，`osu/lazer/fields.rs:5,7,8-12`）：12 字节标记模式 `MARKER_PATTERN`、站点位移候选表 `SITE_DELTAS`（首项 `0x24`）、GameBase 多跳 `GAME_BASE_HOPS`（`site → +0x0 → +0x218 → +0x310`）。
- **偏移表**（来自 `tools/lazer-offsets-gen/`，SOS + IL 双见证）：每个 `Type.Field → offset`、`game_base_vtable`、版本键 `(lazer 版本, runtime 版本, 架构)`。
- **表梯子**（`desktop/src/osu/lazer/table.rs`）：① `$MMA_OFFSETS_DIR` 或 `$MMA_LAZER_OFFSETS` → ② `%APPDATA%\ManiaMapAnalyser\offsets\lazer\`（Linux 为 `$XDG_DATA_HOME/ManiaMapAnalyser/offsets/lazer/` 或 `~/.local/share/ManiaMapAnalyser/offsets/lazer/`，远端更新/用户生成的本地缓存）→ ③ `<壳 exe 目录>\offsets\lazer\<lazer>__<runtime>__<arch>.json` → ④ 同目录兼容旧路径 `<壳 exe 目录>\lazer-offsets\` → ⑤ 编译期内嵌默认表（`DEFAULT_LAZER_TABLE_JSON`，`offsets/lazer_table.rs:5` 以 `include_str!` 内嵌，**绝不回落到不存在的状态**）。同键多张表时按可选段完整度（`results` / `score` / `mods`）优先完整表，避免 APPDATA 里的旧版局部生成表遮住壳目录的随包完整表；**跨版本旧表绝不参与补段**（旧偏移不可信）。
- **`game_base_vtable` 不是准入条件**：它是运行期 MethodTable 指针（ASLR），跨进程必然不同，只作见证/溯源（`desktop/src/osu/lazer/resolve.rs:220` 的 `vtable_witness_note`）。
- **L1 结构证明**是跨进程可用的那一版：链能解通 + `[gameBase]` 对齐可读 + 会话内 MT 稳定 + 表侧字段探针（`desktop/src/osu/lazer/resolve.rs` 的 L1 结构证明；`desktop/src/osu/invariants.rs` 的 I-06 lazer 分支）。多个候选时 attach 用已加载表的 `runtime_probe` 逐个校验 `[gameBase]` 的 EEType 类型名来选正确的 GameBase（`frame.rs::attach`，2026-12-24 修复：否则可能选中伪候选，导致全部字段降级）。
- **`state.name` 的来源**（Step 10f）：屏幕栈 `_array`/`_size` → 屏幕对象的 MethodTable → EEType 的 `token@+0x8` / `loader_module@+0x18` / `Module.image_base@+0xc8` → 优先查表内 `runtime.typedefs`（现已默认留空），缺项时直接从目标程序集 PE 元数据解析 TypeDef 名字并按会话缓存（Windows 按 `(image_base, rid)` 缓存在 `Attach`；Linux 懒打开 `osu.Game.dll` 用 `DiskPe` + `FileExt::read_exact_at` 按 `rid` 缓存） → 我们自己的"类型名 → 状态名"映射表（观测集外的类型名**不猜**，报 `<类型名>-not-in-observed-set` 并降级）。
- **不再在 lazer JSON 中固化 `runtime.typedefs`**：IL 中间新增类型会让其后所有 RID 位移（例如 2026.1231 新增 `osu.Game.Seasonal.MainMenuCountdownLighting` 及 3 个嵌套类型后，屏幕类 RID 全部 +4：`OsuScreenStack` `0x353`→`0x357`、`SoloResultsScreenV2` `0x522`→`0x526`），而每张表冗余 2,000+ 条类型名占约 97.5% 体积；现改由运行时 PE 元数据动态解析并保留 `runtime.{eetype,module,screen_array}`。兼容注意：Windows `v3.0.0–v3.1.1` 已有 `read_pe_typedef_name` 回退可直接读取无 `typedefs` 的表；**Linux `<= v3.1.1` 旧壳无 `DiskPe` 回退，拉取新 manifest 前需升级到本版本**。
- **结算判定数（`resultsScreen.hits`）走表的 `results` 段**（`desktop/src/osu/lazer/results.rs`）：`ScreenStack` 栈顶的结算屏 `+score_offset` → `ScoreInfo`；2026.1223 的 `SoloResultsScreenV2` 该槽指向 `Bindable<IScoreInfo>`，再按 `score_bindable_value_offset` 读 `.value` → `ScoreInfo`（旧 `ResultsScreen` 无此键、直接到 `ScoreInfo`）。判定数有两个来源、读侧都支持：① `+statistics_offset` → `System.String <StatisticsJson>`（**入库过的成绩**，如回放/历史成绩）；② `+statistics_dict_offset` → `ScoreInfo.statistics`（`Dictionary<HitResult,int>`，**刚打完还没入库的活成绩**只有它有值——此时 JSON 是空串），按 `+dict_entries_offset` 枚举 entry、用 `hit_result_values`（`HitResult` 枚举序号→判定名）映射成载荷六键（`geki/300/katu/100/50/0`，与页面 `livePpCounts.extractCounts` 同口径）。同一段里 `+player_offset` 读 `ResultsScreen.<player>` 的运行时类型（`ReplayPlayer` ⇒ `replay:true`，覆盖"从回放进入结算屏"这一态）；类型读不到时 fail-closed，本帧不发布 hits。所有位移由 `live` 在**结算屏上**按"IL 字段相邻关系 + 运行时类型名"实测出来（不是常量）；表里没有可用的 hits 来源就整段降级，绝不 0 占位。
- **mods 的来源是 `SelectedMods` 链**（`selected_mods → Bindable<...>.value`）：`read_lazer_mods` 逐元素解析运行时类型名得到 acronym；自定义设置按偏移表的 `mods` 段读（DT/HT/NC/DC 的 `SpeedChange` 是 `BindableDouble`，`f64@+0x40`；DA 的 `DrainRate`/`OverallDifficulty` 是 `DifficultyBindable`，其内部 `BindableFloat CurrentNumber@+0x60` 的 `f32@+0x40` 才是值；`ExtendedLimits` 是 `BindableBool`）。活体验证（2026-10-20，Lazer 2026.1005）DT 1.2x + DA OD 15/HP 5.5 均逐值读出；表无 `mods` 段时只保留旧倍速启发式、**不猜 DA 的 OD**。详见 [desktop/docs/lazer-mod-settings.md](../../desktop/docs/lazer-mod-settings.md)。
- **结算屏 mods 的优先级**：`ScoreInfo.ModsJson`（该成绩自己的）优先；只有刚打完、尚未入库导致 ModsJson 不可用时，才沿用本局 play 帧的 `SelectedMods`。历史成绩/回放**绝不**复用上一局的 mods；离开 play/result 后缓存立即失效。这修复了“打完 1.3x 后清空模组，打开任意历史成绩仍显示 1.3x”的残留问题（2026-11-10）。
- **`Bindable<T>.value` 的偏移依赖 `T`**：查表键必须包含实例化实参，多个实例化命中 ⇒ 拒读并降级（OPEN-03 的修正：`NonNullableBindable<WorkingBeatmap>` 上是 `+0x20`，`+0x40` 是 `<Description>`）。
- **字符串字段也由表驱动**：`System.String._stringLength@+0x08` / `_firstChar@+0x0C` 缺任一 ⇒ 所有字符串类字段降级，绝不退回写死的 `0x08/0x0C`（`desktop/src/osu/lazer/fields.rs:138-139` 的 `F_STRING_LENGTH` / `F_STRING_CHARS`）。

### 3.4 纯数据表化、Schema 校验与全自动分发体系（P2）

为了实现游戏更新后"只换表、不换二进制"，P2 引入了完整的表数据化与全自动生命周期体系：

1. **统一数据表目录（`desktop/offsets/`）**：
   - `desktop/offsets/stable/stable__x86.json`：包含 stable 的 7 枚锚点、特征字节码（含通配符 `??`）、相对位移与验证信息。
   - `desktop/offsets/lazer/*.json`：包含 lazer 的类型字段偏移映射、游戏版本、运行时版本与架构。
   - `desktop/offsets/manifest.json`：schema 3 清单，含每表 `revision`、SHA-256、表级 Ed25519 签名，以及绑定清单元数据的 `manifest_signature`。
2. **纯数据红线与 Schema 严格校验**：
   - 内存特征表为纯静态 JSON，**严禁包含任何可执行代码、宏或脚本语义**（解析器防御性拦截包含 `<script>`、`eval`、`javascript:` 等字符串）。
   - 严格类型与范围校验（`validate_stable_schema`, `validate_lazer_schema`）：校验 pattern 字符合法性、签名长度（`4..=64` 字节）、位移合理范围（`±1048576` 字节）、字符串字段长度限制（≤256 字符），任何非法结构立即拒绝加载。
3. **随包分发的活体生成器（Live Generator，`gen.exe`）**：
   - 基于 `tools/lazer-offsets-gen/main.rs` 与 `live.rs` 编译为轻量独立工具随 `release.ps1` 一同打包。
   - **零 .NET SDK、零游戏挂起**：通过 `OpenProcess` 只读句柄在 1 秒内完成内存扫描定位，解析 MethodTable 与字段布局。
   - **活体自校验门禁**：生成后立即在运行中游戏的真实内存上执行解引用多跳验证：`site → GameBase → Beatmap → WorkingBeatmap → BeatmapInfo → MD5Hash`，唯有验证出 32 字符合法十六进制哈希并成功解析屏幕栈顶部状态名，才允许落盘。
   - **分段保留**：`results` / `score` / `mods` 只在对应界面（结算屏 / play / 选歌）才能测到；生成器只会把**同版本**同目录旧表中本次未测到的段补回新表，避免在选歌页一键生成时把 LaneAcc 或结算反馈的段覆盖掉；跨版本旧表不参与。
   - 提供 HTTP 端点 `POST /offsets/generate` 与壳设置页一键按钮。
4. **Ed25519 签名远端表、revision 门与可见失败**：
   - 壳内固化 Master 公钥（32 字节 Ed25519 公钥）。
   - 提供 `POST /offsets/update` 端点，从官方源获取 `manifest.json`；schema 3 要求 `manifest_signature`（对去掉该字段后的 canonical JSON 签名，绑定 `updated_at`、表列表与每张表的元数据），并逐表校验 SHA-256 与 Ed25519 签名。
   - 清单只接受 `client` 为 `stable` / `lazer` / `ppysb`，`filename` 必须是安全 basename；表 JSON 与 manifest 必须保持 LF；下载带连接/总超时、重试与大小上限。
   - 版本门使用单调 `revision`：stable/ppysb 的 revision 写在表 JSON 内，lazer 由 `lazer_version` 推导；远端 revision 严格更高时原子写入 `%APPDATA%\ManiaMapAnalyser\offsets\`。同 revision 但远端表与本地同 revision 候选内容不同时也允许写入一次（用于修复 Live Generator 重生成出的同版本坏表，不视为降级）；更旧或内容相同的同 revision 只计 `skipped`。手动按钮与每日检查共用更新锁。
   - 下载、验签、schema、revision 或写盘失败会按表返回 `partial` / `error`（含失败文件名与阶段），不再静默成功；无网络时返回 `offline_fallback` 并保留本地/随包表。
5. **stable 维护者专用探测生成器**：
   - `tools/stable-offsets-gen/main.rs`：针对 32 位 `osu!.exe` 执行签名扫描与自证验证，全自动导出符合 `mma-offset-v2` 格式的稳定版特征表；生成时写入当前 UTC 日期作为 `revision`，同一天多次发布可用 `--revision` 手动递增。
6. **L3 影子比对（仅开发期）**：
   - 默认关闭；仅设置 `MMA_OSU_COMPARE=1` 时由 `osu/compare.rs` 启动，用于开发期对拍，不提供设置页入口或 HTTP 端点。

### 3.3 共享的读门槛

| 项 | 值/行为 | 出处 |
|---|---|---|
| 句柄权限 | `PROCESS_VM_READ \| PROCESS_QUERY_INFORMATION`（`0x0410`） | `osu/win.rs:28` |
| 单次读上限 | 1 MiB，超限=错误（不截断） | `osu/win.rs:57`、`osu/scan.rs:14`（`CHUNK_MAX` 引用 `READ_CALL_MAX`） |
| 短读 | =失败（fail-closed） | `osu/win.rs:14-16` |
| C# 字符串上限 | 4096 码元（L2 另给 512 的"合理长度"降级） | `osu/win.rs:61`、`osu/invariants.rs:53` |
| 读取线程节奏 | 250 ms 一拍（`mod::TICK` :45）；对拍记录默认 100 ms | `osu/compare.rs:114-126` |
| 零写入审计 | `desktop/src/osu` 内 `WriteProcessMemory\|VirtualProtect\|CreateRemoteThread\|VirtualAllocEx\|SetWindowsHookEx` = 0 命中 | 计划 §7「零写入审计」；B1 现场 0 命中 |

## 4. 兼容 origin：`127.0.0.1:24062`

`desktop/src/server/osu_compat.rs` 在 24062 上"假装成 tosu 的三条端点"（DEC-15/OPEN-02；端口既不与 24050/24060/24061/17653 冲突，也是"将来换成壳内 WS 中继时页面零改动"的固定 origin）：

| 端点 | 行为 |
|---|---|
| `WS /websocket/v2` | 每 150 ms 推一帧（`osu_compat.rs:488` 的每 150 ms 出帧，常量 `REPLAY_INTERVAL` :44）；**实时模式**推壳内读取线程的最新载荷，`packet()` 为 `None`（未附着/`unhealthy`）时**这一帧不发**；入站消息一律忽略，Close 干净收场 |
| `WS /websocket/commands` | 接受握手（101）后**一帧都不发**（黑洞）——页面每 1 Hz 会连它并请求 `getSettings`，不回包即可（B1 实测 0 帧） |
| `GET /files/beatmap/file` | 200 = 当前谱面 `.osu`（`text/plain; charset=utf-8`）；实时模式下没有当前谱面 ⇒ **404**（绝不回落到别的图）；读盘失败 ⇒ 500 |
| `GET /files/beatmap/background` | 同上，`Content-Type` 由扩展名推定；没有背景字段时 404 |
| 其它路径 | 404 |

- **Host 门禁**：`http::is_local_host(head, 24062)`——只放行 `127.0.0.1:24062` / `localhost:24062` / `[::1]:24062` / 无 Host 头，其余 **403**（`osu_compat.rs:169-172`、`osu_compat.rs:554-556`；raw-socket 实测 `Host: evil.example` ⇒ 403，见 本机证据集（不入库）/B1-replay/host-gate-probe.txt`）。
- **ACAO 是硬要求**：**所有**响应（含 403/404/405/500）统一出口带 `Access-Control-Allow-Origin: *`（`osu_compat.rs:188-202`）——页面在 24061 上跨源取封面并 `getImageData`，缺它封面取色静默失效（A10）。
- **WS 的 Origin 校验**：loopback Origin 或**无 Origin**放行，其它 **403**（`osu_compat.rs:464-486`，与 24061 的 `ws.rs` 同一份判定；非 loopback Origin 实测 403）。
- **回放开关（测试用）**：`MMA_OSU_COMPAT_REPLAY=1` 回到 B1 的固定一张真实 `.osu` + 手写 tosu-v2 包（`osu_compat.rs:80-82`，`replay_enabled()`）；**缺省是实时载荷**。
- **绑定失败不 panic、不 exit**：记 error 日志 + 把「osu! 兼容端点端口 24062 被占用，原生传输不可用」推入 `state.errors`，且**不下发** native 端点（`osu_compat.rs:672-692`，`spawn_osu_compat` 的绑定失败分支）。
- 与 tosu 的有意差异（记录在案）：`play.hits`/`resultsScreen.hits` 只供字段表要求的 6 键（真实 tosu 供 10/9 键，多出的页面不消费）；`resultsScreen` 只给 `{hits,mods,seed}`（v12 起 stable/ppysb 的 `Score.Seed`；lazer 的 seed 在 `mods.array[].settings.seed`）。v9/v10 另供 `mania_hit_events`（局内逐判定）与 `mania_replay_frames`（原始按键帧）供 LaneAcc；v11 供根字段 `replayHash`（回放文件哈希，页面用它校验 24061 的 `replay_pauses` 帧）。这些是壳页面通道的帧，不走 24062 tosu 兼容子集。

## 5. 契约 v6–v14：端点下发、页面切流与判定数据

### 5.1 壳侧下发

`state` 帧新增 `sources.osu`（`desktop/src/frames.rs:191-224` 的 `OsuSource`、`desktop/src/frames.rs:159-168` 的 `OsuTransport`）：

```
osu: { alive, osuTransport: { mode, host, port, wsPath, filesPath },
       gate?, client?, reason?, degradedFields?, phase?, notice?, progress? }
```

- `alive ≡ (mode == "native")`；`mode:"tosu"` 时端点字段仍在下发（只作诊断），但**页面不应用**。
- 值变化**立即推** state 帧（2 s 一拍的检测），不等 30 s 周期帧。
- `mode` 决策是纯函数（`desktop/src/server/osu_source.rs:95-112` 的 `mode_for`）：

| 入参 | 结果 |
|---|---|
| 24062 未绑定 | `tosu`（立即：绝不下发没人听的端口） |
| 壳配置 `osuTransport:"tosu"` | `tosu`（立即：操作者的逃生开关） |
| 读取器正在发布载荷 | `native`（立即） |
| 刚掉线、且此前健康过（< `READER_GRACE_MS` = **25 s**） | `native`（抗抖动：页面留在我们的端点、保留最后一张好卡片） |
| 掉线 ≥ 25 s 或从未健康过 | `tosu`（回落） |

25 s 这个值是为了覆盖一次冷路径全量扫描（实测 12.6–18.6 s；`READER_GRACE_MS = 25_000` 在 `osu_source.rs:49`，冷路径说明 :41-45）。

### 5.2 页面侧：socket 层运行时切换

- `shellState.applyShellState` 读 `payload.sources.osu`（`js/app/sources/shellState.js:70-79`）。
- `appContext.applyOsuTransport`（`js/app/core/appContext.js:89-98`）做**唯一**的切换动作：`state.runtimeOsuHost = "host:port"`（或清空）+ `socket.setHost(getSocketHost(), true)`。
- `getSocketHost()`（`js/app/core/appContext.js:25-31`）是**唯一** host 派生点：WS URL（`socket.js:37` 的 `createConnection`，实际调用点 `socket.js:77` 传入 `/websocket/v2`）、`.osu` 端点（`appContext.js:49-51`）、背景图（`coverTheme.js`）全部由它派生，因此一次覆盖即三处跟随（DEC-20）。
- **绝不写 `state.wsEndpoint`**：它在 `SETTING_CACHE_KEYS` 里，走设置路径会每次切换 `clearResultCache()`（DEC-12）。运行时覆盖另存 `state.runtimeOsuHost`，`state.wsEndpoint` 始终是用户设置的权威值 ⇒ **切传输不清结果缓存**（真机实测 `resultCacheGeneration()` 1→1，见计划 Step 9 进度记录）。
- **只接受合格端点（fail-closed）**：必须 `mode:"native"`、必须当前页是**壳页**（`location.port === "24061"`，`appContext.js:43-47`）、host 非空、端口 1..=65535、且 `wsPath`/`filesPath` **逐字等于**页面自己的 `/websocket/v2` 与 `/files/beatmap`；任一不符即拒绝覆盖（仍走 tosu）。浏览器 tosu 页（24050）永不接受覆盖。
- `socket.setHost` 关闭**曾创建过的全部** socket（`this.allSockets` 集合，`js/app/socket.js:13-35`）——`sockets` 以 URL 为键、`/websocket/commands` 可能被打开两次，只遍历 map 会漏掉被覆盖的那条（A11 的修法）。
- **native 位进路由**：`state.shellOsuNativeAlive` 同时用于 L3' 存活回窗（`js/app/sources/sourceManager.js:130`）与 osu 败方门控（`sourceManager.js:196-197`）——缺它原生帧会被当成"败方帧"静默缓冲，用户可见现象是**换图不更新**（DEC-21 缺陷①）。
- **壳主窗策略**（DEC-21 缺陷②）：壳配置 `osuTransport != "tosu"`（缺省 `auto`）时，主窗**一律**落 `http://127.0.0.1:24061/`；只有显式 `"osuTransport": "tosu"` 才维持旧策略（在线 ⇒ tosu 插件页）——主窗落 tosu 页时端点下发与桥都不可达（`desktop/src/app/url.rs:7` 的 `startup_url`）。
- **扫描提示**（Step 9e/9f）：壳把 L0 附着/扫描相位写成 `phase`（闭集 `waiting-for-game` / `attaching` / `scanning` / `healthy` / `unavailable`，`osu/mod.rs:84` 的 `Phase` 枚举 / `:114` 的 `phase_for`）+ 英文 `notice` + 实测 `progress`；页面只在自己的元素 `#osu-scan-hint`（`index.html:25`）渲染那句话（`js/app/sources/osuScanHint.js`、纯规则在 `osuScanHintRules.js`）。三条纪律：**只写自己的元素**（借写共享 `#status` 会被别的写手打掉，真机实测只闪 ~300 ms）、**同一相位值内"载荷到过"粘住不复活**、**只在壳页**（浏览器 tosu 页不提示）。真机实测提示连续可见 25 s。

### 5.3 LaneAcc 判定事件与原始帧（v10）

- 壳在 `osu/runner.rs` 的全量帧之间按 100 ms 轮询 `Player → ScoreProcessor.hitEvents`；事件写入
  `HitEventLog`，由 `server/hit_events.rs` 合并后广播 `mania_hit_events`。
- 表 `score` 段：`player_score_processor` / `hit_events` / `hit_object` / `time_offset` / `result` /
  `column` / `stride`。缺失或坏值 ⇒ 不发帧（整段降级）。
- **Stable 生产者**（2026-11-06 起）：
  - `Score+0x34` 的 `List<ReplayFrame>` → `mania_replay_frames`：顶部 Stable V1 重判，以及
    Stable **V2** 的分轨/左右手（页面 `stable-sim` 从原始帧 + 谱面自己算每 note 头/尾）；
  - `gameplay+0xDC` 的 `List<Note>`（note `+0x10` time / `+0x14` end / `+0xA0` hold /
    `+0xA4` press / `+0xA8` release / `+0x9C` column / `+0x5C` judgement）→ 同一
    `mania_hit_events`，承载**游戏自己的 per-note 判定**；页面 `scoreMode:"stable-native"`
    直接计数，Stable **V1** 分轨/左右手精确。V2 局不使用 note-list 的 `+0x5C`/`+0xA8`；
    AlterLuna 4K SV2（5,110 判定）由原始帧路径逐档 + per-hand 全等。7K SV2 暂无实机样本。
  - 顶部方向：正常 Stable 顶部 `ScoreV2`（V1 native → 305 权重），分轨 V1；开 SV2 顶部
    `ScoreV1`（原始帧 V1），分轨 V2；`SCOREV2_BIT` 只从 mod 容器 XOR 取，不能按
    `[score+0x54]` 非零补位（V1 局它也非零）。
  - 表可选段：`topology.replay`（原始帧）与 `topology.notes`（per-note）；旧表缺段 ⇒
    顶部占位 / 分轨提示更新偏移表。`stable__x86.json` 两段都有；
- 页面刷新/重连发 `laneacc_sync`，壳只向当前连接按入队顺序回放全量（判定事件 ≤2048 条/帧、原始帧 ≤4096 帧/块，首帧 reset，带可选 `session` / `offset` 元数据）。
- 详细公式与 UI 见 [lane-acc.md](lane-acc.md)。

## 6. 能力边界

### 6.1 stable（32 位）

已发布字段 = 计划 §3.3 的完整字段表（本步的字段实现在 `desktop/src/osu/packet.rs`）：`client` / `replay`（回放播放时发 `true`）/ `replayHash`（v11，64-hex 回放文件哈希，回放暂停数据面用）/ `state.name`（观测集内 6 个状态，见下）/ `beatmap.{id,set,md5,checksum 兼容键,artist,title,version,mapper}` / `files.{beatmap,background,audio}` / `folders.{songs,beatmap,game}` / `directPath.*` / `beatmap.time.{live,firstObject,lastObject,mp3Length}` / `menu.mods` / `play.mods` / `resultsScreen.mods` / `play.hits` / `resultsScreen.hits` / `play.seed` / `resultsScreen.seed` / `game.paused`（停滞推导，镜像 tosu，DEC-13；页面侧会等时钟真正前进并持续 500ms 再确认，避免 Stable 开局加载误判）。

- **`state.name` 的名字表只能来自实测观测集**（硬约束：不得从 tosu 源码抄写）：`OBSERVED_STATE_NAMES`（`osu/model.rs:154-161`）登记 `0/menu`、`1/edit`、`2/play`、`4/selectEdit`、`5/selectPlay`、`7/resultScreen` 六个，来源 = P8 扫掠台账（本机证据集（不入库）/P8/sweep-20260928b/observations.jsonl`）。观测集外索引 ⇒ 发 `""` + 降级（**不判 unhealthy**，否则会在选歌等日常态冻结）。
- **`firstObject`/`lastObject` 由我们解析 `.osu`**，口径见 DEC-22：首个对象的 `startTime` / **文件顺序最后一个对象的 `endTime`**（不是 `max(endTime)`），都不做 rate 缩放；回退与不变量在 `osu/beatmap_file.rs` + `osu/invariants.rs`。

### 6.2 lazer（64 位）

今天一个健康的 lazer 目标发布：`client:"lazer"` + `state.{name,number}` + `beatmap.{id,set,md5,兼容键,version,artist,title,mapper}` + `files.beatmap` + `folders.songs` + `directPath.beatmapFile` + `beatmap.time.{live,firstObject,lastObject}` + `menu.mods`/`play.mods`/`resultsScreen.mods`（`SelectedMods` 链，按表里的 `mods` 段读自定义 `speed_change` / DA 的 `overall_difficulty`、`drain_rate`、`extended_limits`）+ `resultsScreen.hits`（**仅当表里有 `results` 段**：结算屏 `ScoreInfo.StatisticsJson`）+ `replayHash`（v11，**仅当表里有 `score.score_hash` / `results.score_hash`**）；**并逐条上报缺来源的字段**（见 §6.3）。

- **Lazer 存储根（`folders.songs`）的解析顺序**：壳配置 `lazerStorageRoot` / `MMA_LAZER_STORAGE_ROOT`（显式数据根）→ `storage.ini` 的 `FullPath`（自定义数据目录）→ 默认 `%APPDATA%\osu\files`（兼容 `%APPDATA%\osu!\files`）。**默认 Lazer 安装不会生成 `storage.ini`**，因此不能把 `storage.ini` 当作必需文件；候选目录必须实际存在，否则不发布 `folders.songs`（24062 会按“没有当前谱面”处理，而不是把不存在的路径当成读盘失败）。修改 `lazerStorageRoot` 后需重启壳重新附着读取器。
- 真机对拍（2026-09-29/30，`lazer 2026.921.0.0 / .NET 10.0.12 / x64`）：`client` / `checksum` / `title` / `version` / `artist` / `mapper` / `id` / `set` / `files.beatmap` 与同刻 tosu **逐字节相等**；`state.name`/`state.number` 逐值相等（62 s / 400 帧 / `avg_fps 6.45` / 0 脱附）；`beatmap.time.live` 差 38 ms（独立采样相位）。逐项核对（本地记录不入库）：contract-v6/D-notes.md` §17–§19。
- **状态映射只对已对拍的态负责**：`selectPlay`（活机对拍）与 `menu`（dump 结构见证）已证；`edit` / `selectEdit` / `play` / `resultScreen` 的类型名在表里、映射规则已写，但**未与 tosu 活机对拍**（D-notes §19.5 末段）。

### 6.3 lazer 已知缺口（逐条记档）

| 载荷字段 | 降级原因字面量 | 机制原因 |
|---|---|---|
| `resultsScreen.hits` | `resultsScreen.hits:offsets-missing-results-section` | 计数域在 `ScoreInfo.<StatisticsJson>`（入库过的成绩）与 `ScoreInfo.statistics` 字典（刚打完的活成绩）里。表的 `results` 段由 `live` 在**结算屏上**实测写入（`score_offset` / `statistics_offset` / `statistics_dict_offset` / `dict_entries_offset` / `hit_result_values` / `player_offset` / `score_bindable_value_offset`）；`live` 生成表时游戏不在结算屏 ⇒ 本次不测这一段，但生成器只从同版本旧表保留该段，不会把随包完整表覆盖成缺段表；跨版本旧表不参与。旧表也没有该段时才整段降级（反馈条给出非交互提示）。dump 链路（`extract → emit`）尚未产出这一段 |
| `play.hits` | `play.hits:offsets-missing-score-chain` | 局内游玩判定数：从 `Player.ScoreProcessor.ScoreResultCounts` 字典读取（表里 `score.score_result_counts` 偏移）。偏移表缺失该字段或游戏处于非 play 状态时降级；生成器同样只在同版本旧表中保留 `score` 段 |
| `files.background` / `files.audio` | `files.background:offsets-missing-BeatmapSetInfo.Files` | 需要 `BeatmapSetInfo.<Files>` 列表的**元素**（`filename` + `hash`），而 `dumpobj` 对数组只回 `Fields: None` ⇒ 需要"数组元素布局"的表格式扩展（`dumparray` 见证） |

⇒ `mods` 已接通（`SelectedMods` 链 + `lazer_mods`），`resultsScreen.hits` 在表含 `results` 段时可用，`play.hits` 在表含 `score.score_result_counts` 时可用（Live PP 面完整支持）；未接通表或非 play 状态时仍遵循"**绝不编造**"的取舍（缺字段 = 不出现在载荷里 + 上报原因，绝不发 0/占位/沿用上一帧）。

### 6.4 明确不做

| 项 | 结论 |
|---|---|
| Linux 内存读取 | x86_64 上支持 osu!lazer LaneAcc，谱面和游戏状态经 tosu 传输 |
| "已验证 exe 哈希"白名单硬门 | 不做（DEC-05/REJ-02）；`unsupported-build:<hash>` 只是**人工诊断标签**，没有任何哈希白名单会让它自动触发 |
| 第五来源（`osun:` identity / 独立帧型） | 不做（REJ-03） |
| 壳内 WS 中继（页面永远只看壳） | 暂缓（REJ-07，DEC-06 的升级路径；固定 24062 就是为它留的） |
| lazer 官方 IPC / WS 取状态 | 不做（REJ-05：实测无可用出口） |
| `paused` 的"更准语义" | 不做，先镜像 tosu 的停滞推导（DEC-13 / OPEN-05） |

## 7. 失败语义

### 7.1 reason 闭集（11 个字面量，唯一权威 `desktop/src/osu/model.rs:21-59` 的 `Reason` 枚举 + `:59` 的 `all_literals`）

| 字面量 | 语义 | 触发面 |
|---|---|---|
| `process-not-found` | 没找到唯一目标进程 | 发现层 |
| `multiple-instances` | 同一位数下有多个候选 | 发现层 |
| `client-ambiguous` | 分不出客户端（PE machine 非 0x014C/0x8664） | 发现层 |
| `signature-miss:<key>` | 某枚**必需**锚点未命中（key = `patterns::Anchor::key`） | L0 |
| `unsupported-build:<hash>` | 人工诊断标签（非自动门） | 人工标注 |
| `lazer-offsets-missing:<ver>` | lazer 偏移表缺失/不可用 | L0（lazer） |
| `access-denied` | `OpenProcess` 被拒或某段内存读不动 | 发现/读取层 |
| `platform-unsupported` | 非 Windows | 平台层 |
| `read-error` | 其它读取失败（含短读） | 读取层 |
| `invariant-failed:<field>` | L1/L2 硬失败（field = 不变量字段名） | L1/L2 |
| `shadow-mismatch:<field>` | L3 影子比对连续不一致（升级后回落时用） | L3 |

- 前三条是**进程选择**类原因（`Reason::is_discovery`，`model.rs:93-98`）：**新附着**时清掉（它们描述的是上一次发现时的进程集合）；读取/定址类原因**不清**，只能靠"重解析 + 清白帧"退出。
- `signature-miss:<key>` / `lazer-offsets-missing:<ver>` 的值变化**立即推** state 帧（`sources.osu` 的值变即推），不等 30 s 周期。

### 7.2 `degradedFields`

形状 = `<载荷字段>:<原因>` 的字符串清单（`desktop/docs/CONTRACT.md` §8；内容说明见 §8 的 `degradedFields` 段）。来源两条：① 读取器每帧的字段级降级（lazer 侧 = `desktop/src/osu/lazer/frame.rs:81` 的 `read_frame`（`gaps` :94）：表缺口 `offsets-<LookupError>`、链读失败 `read-<跳>`、字符串布局 `string-layout`、形状不符 `shape`，以及 `<类型名>-not-in-observed-set` 这类映射缺口）；② 整表缺失时的"因此没有来源"清单（`lazer::missing_table_degraded_fields()`，随 `lazer-offsets-missing:<ver>` 一起下发）。两者都经 `invariants.rs::evaluate` **原样并入**门的上报（顺序保持、逐条去重）。页面只按"键在不在/前缀"消费，不解析原因里的数字。

### 7.3 逐状态的帧与文件路由行为

门的输出是一个**闭集动作**（`FrameAction`，`osu/invariants.rs:869-898`）：`publish` / `freeze-state-only` / `hold-last-good` / `stop`。

| 情形 | WS 帧 | 两条文件路由 |
|---|---|---|
| 正常 | 全量载荷（可能带 `degradedFields`） | 200 = **本帧**发布的谱面 |
| **字段级冻结**（DEC-18：硬失败累计但未到 `unhealthy`） | 只发 `client` + `state`（**省略 `beatmap`**） | 404 |
| **身份保持**（Step 9g：冻结由身份指针 `beatmap.object` 的**瞬态**失败引起，且距本次冻结里第一次这类失败 < `IDENTITY_HOLD_GRACE` = 2.5 s） | 发**最后一张好图**的 `beatmap`/`files`/`directPath`/`folders` + **本帧** `state` | 200 = **同一张图**的文件（身份逐字一致才供奉） |
| 保持期内出现**已对拍**的换图（内存 md5 == 磁盘 `.osu` 的 md5） | 立刻 `publish` 新图（保持旧图 = 已知的错误答案） | 200 = 新图 |
| `unhealthy`（硬失败到 `INVARIANT_STRIKES`，或 L0 失败） | **一帧都不发** | 404 |

为什么要字段级冻结而不是整包停发：页面 L1 的 `isInPlayState` 靠 `state.name` 维生，60 s 的 L2 窗口一过期就把路由甩离 osu（DEC-18）。为什么要身份保持：页面把一切都键在 identity 上，扣留它会触发重抓 ⇒ 把 24062 的 404 原样渲染成用户可见的错误（结算界面那条 `Request failed with status 404`，Step 9g 的真机现象）；保持的是**同一张图上一次验证过的值**，既不可见、也不可能编造出另一张图。文件路由另有 `held_fresh` 判据（距读者最后一次处理帧仍在 2.5 s 内），窗口过后逐字回到 404 —— 那段时间里"最后一张好图"已是无界陈旧值（`osu/packet.rs:128-151` 的 7 行规则表，`route_payload` 定义于 :151）。

### 7.4 页面侧对瞬态失败的处置

- **抓谱面文件失败只对壳原生端点按阶梯重试**（1/2/4/8/10 s，总约 25 s）：`js/app/sources/beatmapFetchRetry.js` 的重试状态闭集 = `{404, 500, 502, 503, 504}`；`403`（Host 门禁）/`405`（方法）不重试（语义错误，重试只是白等）；**tosu 通道（无壳 / `mode:"tosu"`）逐字节不变**（native 位未生效 ⇒ 恒不重试，错误照旧原样抛出）。重试前后各判一次 stale 守卫，被取代的请求不重试、不返回。
- **读取器恢复后自动补算**：`shellState.applyShellState` 观察到 `sources.osu.phase` 从 `scanning` / `attaching` / `unavailable` 回到 `healthy` 时，会触发一次 `scheduleRecompute("osu-reader-recovered")`。原因：同一 identity 的后续帧在 `socketHandlers.applyBeatmapState` 会早退，不会重跑分析；不补这一下，掉线期间失败的同一张图会一直停在 `Load failed`（issue #132）。
- 真机结果：结算界面的 gate 行从 400 行降到 **2 次 `action=HoldLastGood`**，404 从页面消失（计划 Step 9 进度记录；复测方法见 `D-notes.md` §14.7）。

## 8. 健康状态机（L0–L3）

四层门（DEC-17）：**L0 锚点解析**（附着时/进程变化时/失败刷新时）→ **L1 结构校验**（每次读：整块读满 + 候选自证 + 指针合理性）→ **L2 不变量**（`osu/invariants.rs` 的 I-01…I-10；无状态者每帧判、时序性者只在状态迁移那一帧判）→ **L3 影子比对**（仅开发期 `MMA_OSU_COMPARE=1` 时启用；`osu/shadow.rs` 纯函数 + `osu/compare.rs` IO 驱动）。

四态（`invariants.rs:849-862` 的 `HealthState`）：`idle`（没目标）/ `healthy` / `degraded`（出帧 + 上报缺字段）/ `unhealthy`（不出帧）。

门常数（`invariants.rs:41-96`，实现期不得再选）：

| 常数 | 值 | 语义 |
|---|---|---|
| `INVARIANT_STRIKES` | 3 | 连续硬失败次数达到即 `unhealthy`（250 ms 一拍 ⇒ 亚秒级停帧） |
| `RECOVERY_CLEAN_FRAMES` | 20 | 恢复所需的连续清白帧（≈5 s @250 ms） |
| `FREEZE_WINDOW` | 30 s | 冻结的**有界窗口**；到期强制重解析锚点（不得靠"值看起来合理"退出） |
| `BACKOFF_SECONDS` | 2/4/8/16/30 | L0 连续失败后的退避阶梯（最后一档封顶） |
| `IDENTITY_HOLD_GRACE` | 2.5 s | 身份保持窗口（§7.3） |
| `HOLDABLE_HARD_FIELDS` | `beatmap.object` | 唯一可保持的硬失败字段 |
| `MIN_DWELL` | 10 s | **已定义但当前无消费者**（全壳 grep 只有定义处）——"切换推迟到非 play 态"由页面路由与抗抖动窗口承担 |

退出冻结的三条路（`invariants.rs:25-31`，都得记 reason）：① 锚点重解析成功 + 随后 20 帧全清；② 有界窗口到期强制重解析；③ 原因**本身已失效**（新附着清掉进程选择类原因）。

附着/重连的时间常数（`osu/mod.rs:35-47`，`sweep_delay` :58）：附着失败重试 2 s；兜底 PID 扫描失败 30 s；**曾附着过的目标刚丢**的 30 s 窗口内 1 s 一拍（快重连）；其后 2/4/8/16/30 s 退避。

相位机（`osu/mod.rs:82-109` 的 `Phase` 枚举 / `:114-135` 的 `phase_for`）：`waiting-for-game`（从没附着过且原因就是"进程不在"）/ `attaching`（目标丢了正在重附着）/ `scanning`（已附着、锚点未定址）/ `healthy`（L1+ 正在出帧）/ `unavailable`（锚点已定址但门停帧）；`notice` 只在会带提示的三相非空，`progress` 只在 `scanning` 出现。**提示与进度只在"原生传输结构性可达"时下发**（24062 已绑定且操作者没强制 tosu）：判据**不是** `mode`（冷启动时 `mode` 恰是 `"tosu"`，而那一刻页面正需要这句提示）。

## 9. 操作手册 A：如何定位一次锚点失效

**现象**：卡片停更/源点变灰；`sources.osu.reason` 出现字面量（页面状态行与壳日志都会给出）。

1. **先看 state 帧与日志里的 reason 字面量**（§7.1）。壳侧日志的稳定前缀（按日志顺序）：
   - `[osu] no target: …`（发现层；后跟 `[osu] attach retry in …ms`）
   - `[osu] anchor scan failed (attempt N): signature-miss:<key>` / `[osu] lazer L0 failed (attempt N): …`
   - `[osu] scan <key> -> N hit(s) chosen=Some("0x…")`、`[osu] diag <key> candidate=0x… reject=<slot|object|ruleset|vtable> … why=…`（候选被哪条判据拒掉）
   - `[osu] scan filter#N regions=… bytes=… elapsed=…ms unresolved=["statusPtr", …]`（两档过滤器的扫描预算与未解析项）
   - `[osu] gate: state=<…> action=<…> transition reason=<…>`（门迁移；`freeze-state-only`/`stop`/`hold-last-good` 都在这里）
   - `[osu] phase=<相位> …`（相位跳变；跳进 `healthy` 的那一行带刚结束的扫描实测 `scan_ms=`/`filter=`/`regions=`/`bytes=`）
2. **拿 reason 里的 key 去台账对号**：`desktop/src/osu/patterns.rs` 的 `ANCHORS`（stable，7 枚）或 `tools/lazer-offsets-gen/spec.rs` 的锚点/跳序（lazer）。台账每枚都写了 `derivation`（为什么这串字节能定位该全局量）与 `evidence`（当时怎么证实的），**按推导重新推导一次**比重扫更重要——签名失配通常意味着这次更新动了那段代码。
3. **区分"签名没命中"与"签名命中但语义漂了"**：前者是 `signature-miss:<key>` + 日志里 `0 hit(s)`；后者表现为命中 1 次却反复被候选自证拒（`reject=slot/object/ruleset/vtable`），或以 `invariant-failed:<field>` 冻结——这正是 L1/L2 存在的理由。
4. **lazer 先查表**：`lazer-offsets-missing:<ver>` ⇒ 走 §10 重建表；日志里 `[osu] lazer offsets: FALLBACK TABLE …` 说明在走就近回落（表键与目标版本不同），而**没有**这一行 = 精确命中。
5. **用破坏性签名测试确认"停帧而不是发假数据"**（验收口径，C2 现场）：变体 A（改锚点模式的一个字节）⇒ `[osu] scan statusPtr -> 0 hit(s)`、门报 `signature-miss:statusPtr`、**0 帧伪造值**；变体 B（把状态索引 `+100`，模拟"读到垃圾"）⇒ 先 `action=FreezeStateOnly transition reason=invariant-failed:state.name`（冻结帧仍带 `state.name`），再到 `action=Stop` + `unhealthy`；解除锚点到 `unhealthy` 约 **1.4 s**。逐字日志：本机证据集（不入库）/C2-stable-full/corruption-test.txt`（另有 `corruption-A.jsonl` / `corruption-B.jsonl`）。
6. **修复后的判据**：日志出现 `[osu] anchors resolved in …ms: statusPtr=… baseAddr=… …`（stable）或 `[osu] lazer: L1 proof passed (structural) — gameBase=… anchors=1 scan_ms=…`，随后 `phase=healthy`，且 `sources.osu` 回到 `{alive:true, mode:"native"}`，`degradedFields` 里不再有该字段。

## 10. 操作手册 B：如何重建 lazer 偏移表

完整手册在 `tools/lazer-offsets-gen/README.md`（工具已入库，DEC-23）。端到端命令序列（lazer 正在跑，Windows x64）：

```powershell
# 0) 构建（仓库根目录；裸 rustc、零依赖、--edition 2021 必需）
rustc --edition 2021 -O -A dead_code -o %TEMP%\lazer-offsets-gen.exe tools/lazer-offsets-gen/main.rs

# 1) 先看清要执行的命令（不碰游戏）
%TEMP%\lazer-offsets-gen.exe collect --out %TEMP%\lazer-offsets-gen\run1 --dry-run

# 2) 采 dump（~70 s 游戏挂起、~3 GB；见下面的代价与同意要求）
%TEMP%\lazer-offsets-gen.exe collect --out %TEMP%\lazer-offsets-gen\run1

# 3) 离线提取：扫锚点 → 站点 → 多跳解出 GameBase → dumpobj 逐级解引用 + dump 字节解引用自证
#    （已有表时可加 --table <表.json> / --expect-vtable <hex> / $MMA_LAZER_OFFSETS 一起验候选）
%TEMP%\lazer-offsets-gen.exe extract --dump %TEMP%\lazer-offsets-gen\run1\lazer-<ts>.dmp --out %TEMP%\lazer-offsets-gen\run1

# 4) IL 结构清单（读 lazer 安装目录的托管程序集；--diff 与上一次清单比较字段增删改）
%TEMP%\lazer-offsets-gen.exe il --sos %TEMP%\lazer-offsets-gen\run1\sos-intermediate-<ts>.tsv --out %TEMP%\lazer-offsets-gen\run1 --diff <上一次的 il-inventory.tsv>

# 5) 双见证校验 + 出表，并直接部署到壳 exe 旁
#    ⚠ 自包含发布的 osu!.dll/osu!.exe 文件版本是占位 0.0.0.0 ⇒ 这个构建上 emit 会先拒一次，
#      按提示加 --allow-version-mismatch（不一致会写进表里的 evidence）
%TEMP%\lazer-offsets-gen.exe emit --sos %TEMP%\lazer-offsets-gen\run1\sos-intermediate-<ts>.tsv `
                                --il  %TEMP%\lazer-offsets-gen\run1\il-inventory-<ts>.tsv `
                                --deploy "<放着 mma-shell.exe 的目录>" --allow-version-mismatch
```

- **结算屏判定数（`results` 段）**：`resultsScreen.hits` 的链路是 `ResultsScreen.Score → ScoreInfo` 的 `<StatisticsJson>`（入库过的成绩）或 `statistics` 字典（刚打完的活成绩）；位移（`score_offset` / `statistics_offset` / `statistics_dict_offset` / `dict_entries_offset` / `hit_result_values` / `player_offset` / `score_bindable_value_offset`）由 `live` 在**结算屏上**实测后写进表的 `results` 段；`collect → extract → il → emit` 这条 dump 链路目前**不产出**这一段。所以更新表时请在游戏停在结算屏（真实游玩或回放结束都行）时再跑一次 `temp/lazer-offsets-gen.exe live`：它按 IL 的字段相邻关系 + 运行时类型名定位，并当场用测出的偏移把判定数读回来做自校验（摘要是 `results.witness`）。不在结算屏时表的其余部分照常生成；生成器只从**同版本**旧表保留 `results` 段，跨版本不补。只有同版本旧表也没有该段时，lazer 上才发不出 `resultsScreen.hits`（页面对应提示，不静默）。`score` 段同理：不在 play/replay 时只保留同版本旧表段；新版本必须先在游玩/回放生成 `score`，再到结算屏生成 `results`。
- **dump 采集的代价与挂起**：`dotnet-dump collect` 会**短暂挂起游戏的全部线程**并 spawn `createdump` 子进程（不注入、不写内存、不挂调试器）；本机实测一次 **约 70 s**（最近一次 dump 2.696 GB / pid 22028），落盘前需 ≥4 GB 空闲（`--force` 可跳过检查）。因此采集**只在 dev-time、只在用户同意且在场时**执行；产品内一律走 `ReadProcessMemory`，工具不随发布产物分发。
- **运行位置**：在受限的工作区上下文里 Toolhelp32 只能看到自己那一族进程（表现为"游戏没在跑"）——**从工作区外（如 `%TEMP%`）或普通 shell 启动**即可正常发现游戏（与壳自身的 B2 结论同族）。
- **两见证规则（出表的硬判据）**：每个 offset 必须同时有 ① **SOS 行**（`dumpobj` 打印的 `Offset`，来自真实 dump，中间件里带 transcript 与逐字命令）**且** ② **IL 结构行**（同一字段在 lazer 安装目录的托管程序集元数据里的存在性 + `instance`/`static` + 字段类型 + 显式布局偏移）；第三个见证是 **dump 字节解引用**（引用类型比指针、原始类型比内容、结构体比"字段自身地址 = 对象地址 + Offset"——它同时机械证明了"SOS 的 Offset 基准 = 对象地址"）。两边对不上 ⇒ **丢弃该字段**并在 `emit-report-*.txt` 里逐条列出，绝不"取其一"；元数据推导的偏移**永不作为偏移发布**。另有拒绝门：fixture 未显式放行、`provenance` 非 `dump`、`deref_checked=0`、模块版本不一致（可 `--allow-version-mismatch` 放行但写进 `evidence`）。
- **版本键**：表按 **`(lazer 版本, runtime 版本, 架构)`** 建键，文件名 `<lazer>__<runtime>__<arch>.json`（本机 = `2026.1005.0.0__10.0.12__x64.json`）。runtime 版本变了 ⇒ **新表另存一份**，旧表保留（回落梯子靠它）；`arch` 不同 ⇒ **永不回落**（`offsets.rs` 的架构不匹配不回落）。
- **表落点**：`<壳 exe 目录>\offsets\<client>\<同名文件>`（以及兼容旧路径 `<壳 exe 目录>\lazer-offsets\`；也可用 `$MMA_OFFSETS_DIR` 或 `$MMA_LAZER_OFFSETS` 指向显式位置）。在 P2 中，`release.ps1` 会自动编译随包分发的 `gen.exe` 并完整拷贝 `offsets/` 目录与 schema 3 签名 `manifest.json`，用户亦可通过设置页活体生成或检查远端更新；远端更新失败会在设置页显示具体表名与阶段。
- **自测**：`%TEMP%\lazer-offsets-gen.exe self-test --fixtures tools/lazer-offsets-gen/fixtures --work %TEMP%\lazer-offsets-gen-selftest`（不需要 lazer / dump / 分析器；当前 **35/35**），跑的是真实代码路径（合成 minidump → 锚点扫描 → 链走法 → dump 字节自证 → SOS 中间件装配 → emit 双见证）。
- **刷新前先看差分**：`il --diff <上一版清单>` 的 `ADDED/REMOVED/CHANGED` 段就是"这次更新到底变了什么"，再对照 `emit-report` 的 `omitted` 清单。要发布新字段时改 `spec.rs::WANTED` 后**只重跑 `emit`**（中间件里存了每个被 dump 对象的全部字段行，不必重采 dump）。

## 11. 自检清单（维护者按顺序跑）

| # | 检查 | 命令 | 判据 |
|---|---|---|---|
| 1 | 壳构建 | `cd desktop; cargo build` | 0 warning |
| 2 | 壳单测 + 基线比对 | `cd desktop; cargo test` | 通过数只能增加；**失败名集合**与 本机证据集（不入库）/B1-replay/cargo-test-BASELINE-stashed.txt` **逐名相同**（36 项，全部是沙箱 `temp_dir` `PermissionDenied` 的既有环境失败；新增失败 = 本步引入）。提取名字比对：`Select-String -Path <日志> -Pattern '^test (.+) \.\.\. FAILED'` 取两侧集合作对称差，应为空 |
| 3 | osu 家族单测 + 全量读数 | `cd desktop; cargo test osu::`；`cd desktop; cargo test` | osu 家族全绿；全量 = **511 passed / 0 failed / 1 ignored**（2026-12-24 复跑的实测值） |
| 4 | 影子对拍（tosu 在线） | `cd desktop; $env:MMA_OSU_COMPARE="1"; $env:MMA_OSU_COMPARE_INTERVAL_MS="100"; $env:MMA_OSU_COMPARE_OUT="$env:TEMP\samples.jsonl"; cargo run --release` | `samples.jsonl` 每行有 `cmp`；第一断言 = `cmp.identity` / `cmp.mod_signature` / `cmp.state_name` 逐字节相等；不等/跳过只在 `diff` 里列；`"skipped:<why>"` **不是** `false`。默认关闭，`MMA_OSU_COMPARE=1` 开启；`MMA_OSU_TOSU` 换 tosu 端点；`MMA_OSU_COMPARE_FULL=1` 恢复整包落盘 |
| 5 | 端点探针（HTTP） | `Invoke-WebRequest http://127.0.0.1:24062/files/beatmap/file -UseBasicParsing` | 200 + `Access-Control-Allow-Origin: *`；body = 当前谱面 `.osu`（`text/plain; charset=utf-8`） |
| 6 | Host 门禁 | raw socket（或 `curl -H "Host: evil.example"`）请求 24062 | **403** `{"error":"forbidden host"}` 且带 ACAO；`127.0.0.1:24062` ⇒ 200 |
| 7 | 端点探针（WS） | `node -e` 用内置 `WebSocket` 连 `ws://127.0.0.1:24062/websocket/v2`（Node 24 有全局 WebSocket） | 101；实时模式 ≈6.45 帧/s（真机 `avg_fps 6.45`）；回放模式（`MMA_OSU_COMPAT_REPLAY=1`）32 帧/5 s、帧间隔 153–158 ms；`/websocket/commands` 101 且 0 帧 |
| 8 | 契约版本三处一致 | `grep`：`desktop/src/frames.rs`、页面 `js/app/sources/bridgeClient.js`、`desktop/docs/CONTRACT.md` | 三处都是 `14`，页面接受区间 `[3,14]` |
| 9 | 破坏性签名测试 | 按 §9 第 5 条复制源码到工作区外打补丁、编译、跑 | 变体 A ⇒ `signature-miss:statusPtr` + 0 伪造帧；变体 B ⇒ 冻结帧（带 `state.name`、无 `beatmap`）→ `unhealthy` 停帧，解除锚点到 unhealthy ≈1.4 s |
| 10 | lazer 表存在性与自检 | `Get-Content "<壳 exe 目录>\offsets\lazer\<ver>__<rt>__<arch>.json" -TotalCount 12`；`tools/lazer-offsets-gen` 的 `self-test` | `game_base_vtable` 与 `types` 都非空；自测 35/35 |
| 11 | 零写入审计 | `grep -rn "WriteProcessMemory\|VirtualProtect\|CreateRemoteThread\|VirtualAllocEx\|SetWindowsHookEx" desktop/src/osu` | 0 命中 |
| 12 | 页面语法 | `Get-Content -Raw -Encoding utf8 <file> \| node --input-type=module --check` | exit=0（⚠ 必须用 `--input-type=module --check` 走 stdin：Node 24 的 `node --check <file>.js` 在模块语法推断路径上会**假绿**，为本机实测结论，本地记录不入库） |
| 13 | 版本同步 | `grep`：`ManiaMapAnalyser by Leo_Black/index.js` 的 `_VERSION` 与 `metadata.txt` 的 `Version` | 两者**逐字相同**（当前 `3.1.1`）；`cargo test` 与页面语法检查同时通过 |

## 12. 已知限制与未完成（如实标注）

- **stable 锚点/位移是构建相关**：本机台账固定 `osu!.exe` MD5 `f845ef10bf97c3260b818fc02e73c196`（32 位、FileVersion 1.3.3.8）；换构建就得重扫并按 reason 定位（可使用维护者探测工具 `tools/stable-offsets-gen` 自动提取）。
- **lazer 表是构建相关的**：表键不同 ⇒ 就近回落（**仅在 L1 结构证明通过时**，且大声记日志），或者通过生成器/远端更新生成新表，否则缺表回落 tosu；`arch` 不同一律不回落。
- **lazer 的 7 条字段缺口**（§6.3）需要一次**带 mod 的选歌/游玩态 dump** 与一次表格式扩展（数组元素见证）才能关；在此之前 lazer 的 `modSignature` 只在 NM 时与 tosu 逐字节相等。
- **lazer 状态映射**只对 `selectPlay` / `menu` 有真机对照（§6.2）；其余四态的类型名与规则已就位但**未核实**（需用户走到那些态时用同一条探针复测）。
- **首次附着/锚点失效后的检测时间由扫描决定**：stable 冷启动首次全量扫描实测 7–15 s、破坏性测试现场 11.2 s；lazer 冷路径 12.6–18.6 s（`scan_ms=14426` 为其一例）——这期间页面靠 `#osu-scan-hint` 的提示而不是假数据。
- **`MIN_DWELL` 未接线**（§8）；**保持期内的图表读数是上一份的**（`state.name` 实时，`beatmap.time.live`/hits 是最后一张好图的值，≤2.5 s 或到恢复完成为止，结算界面不可见）。
- **tosu 4.25.1 的已知缺陷（我们的有意偏离）**：它在非结算态发布垃圾 `resultsScreen.mods`（观测 `number=1529628200`），页面在非游玩态取三槽并集 ⇒ tosu 模式下 NM 图会被算成 DT；我们的 native 路径只在结算态发布它（更正确但与 tosu 不同）。见计划 Step 9 进度记录与 `D-notes.md`。
- **结算态不发 `play.mods`（issue #91 的修复；与 tosu 的第二处有意偏离）**：结算时局内链（`gameplay → score`）**正在被释放**——"指针合理"不等于"内容可信"（真机 13 帧结算态里 `score_base` 仍有 2 帧非零、链有效性门直接放行；`expected_pointers` 在结算态本就不列 `gameplay`/`score`），读出的垃圾掩码可能带 DT/HT 这类速率位 ⇒ 页面在非游玩态取三槽并集，整局难度会被误判成上一局的 mod，直到掩码归零才自愈。`mask_for_state` 现在只在 `play` 态发局内掩码；tosu 在结算态给 `play.mods` 填的是**结算链**的值（`buildResultV2.ts` 的 `currentMods`）⇒ 两侧的**页面可见码集**仍相同，影子对拍的 `mod_signature` 一格照旧相等。