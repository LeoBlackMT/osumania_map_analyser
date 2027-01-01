# osu!lazer 内存偏移表结构技术规范 / Offset Table Schema Technical Specification

> 本文档用于记录 `desktop/src/osu/offsets/` 所加载的 osu!lazer 偏移表（JSON）结构、各活体探针段的字段定义与读侧约束。
> 面向开发人员与逆向维护人员，不随发行包向终端用户分发。
> 随包用户说明请参阅 [desktop/offsets/README.md](../offsets/README.md)。

---

## 1. 结构概览 (Overview)

osu!lazer 偏移表是由 `tools/lazer-offsets-gen`（或桌面壳内置的 Live Generator）采集并生成的 JSON 数据表。
表包含基础元数据、版本校验标识（`version`、`file_version`、`clr_version`、`vtable`）、多跳解引用链以及活体探针段（`results`、`mods`、`score`）。

### 1.0 发布修订号（`revision`）

远端更新使用单调递增的 `revision` 而不是字符串版本做先后判断：

- stable / ppysb 表在 JSON 顶层携带 `"revision": <u64>`；旧表缺省为 `0`。
- lazer 表不额外存 `revision`，由 `lazer_version` 推导：`2026.1117` → `20261117`（`lazer_table::lazer_revision_from_version`）。
- `manifest.json` 的 schema_version 为 `3`，除每张表的 `signature` 外还必须有 `manifest_signature`；它签的是去掉该字段后的 canonical JSON，用于绑定 `updated_at`、表列表与每张表的元数据。
- `manifest.json` 的每张表也带 `revision`，必须与表内容一致；远端更新先比较 revision，再决定是否落盘。revision 相同但远端表与本地同 revision 候选的 SHA-256 不同时，也允许覆盖写一次：用于修复 Live Generator 重生成出的同版本坏表（不视为降级）；同内容或更旧才跳过。
- 远端更新只接受 `client` 为 `stable` / `lazer` / `ppysb`、文件名是单一 basename 的清单条目；manifest 与表 JSON 必须保持 LF 字节，签名按精确字节校验。
- `desktop/offsets/lazer/` 仅保留与 `manifest.json` 一致的 4 段式规范文件名（如 `2026.1231.0.0__10.0.16__x64.json`），不再随包存放重复的 3 段短名副本。

### 1.0.1 `runtime` 段与动态 PE 元数据解析

`runtime` 段仅保留 `eetype`、`module`、`screen_array`（及可选 `witness` / `observed`）等结构偏移；`live` 生成器与随包 lazer JSON **不再写入 `runtime.typedefs`**（`RuntimeSection.typedefs` 为 `#[serde(default)]`，保持结构兼容）。运行时解析规则：

- 若表内仍带 `runtime.typedefs`（例如旧表或 `emit` 输出的少量 observed 项），优先命中表内映射；
- 否则直接从 PE 元数据动态解析 TypeDef 名字，并做会话级缓存（Windows 按 `(image_base, rid)` 缓存在 `Attach` 并对元数据头/行计数/`#Strings` 批量读取；Linux 懒打开 `osu.Game.dll` 的 `DiskPe` 文件句柄，用 `FileExt::read_exact_at` 按需读取并按 `rid` 缓存，不把 7 MB+ DLL 整包读入内存）。
- **兼容性**：Windows `v3.0.0–v3.1.1` 旧壳已具备 `read_pe_typedef_name` 回退，可直接消费无 `typedefs` 的表；**Linux `<= v3.1.1` 旧壳无 `DiskPe` 回退，升级至本改动后方可拉取去除了 `typedefs` 的远端 manifest**。

### 1.1 播放时钟链（`beatmap.time.live`）

图表进度线与载荷里的 `beatmap.time.live` 共用同一条链：

```
OsuGameDesktop.beatmapClock
  → FramedBeatmapClock.interpolatedTrack
  → InterpolatingFramedClock.<CurrentTime>k__BackingField
```

读侧在加载偏移表时会现场解一次这条链做结构自证（`lazer/resolve.rs::table_probe`）：`<CurrentTime>` 必须是有限的毫秒值，且只能是 `0`（时钟未启动）或 `>= 0.5ms` 的真实读数。lazer 更新会让链上**任意一跳**的字段移位：2026.1117 移的是 `OsuGameDesktop.beatmapClock`（1240→1248），2026.1215 的 PR #39259 给 `FramedBeatmapClock` 新增 `onlineOffsetClock` 后移的是 `interpolatedTrack`（560→568）。读到的 8 字节落错对象时往往是次正规小数，`round()` 后恒为 0——表现就是图表游标一直停在谱面起点。该自证会拒绝这类表，并优先选择同键候选里能解出真实时钟的那一张（例如随包修正表而不是 APPDATA 里的旧缓存）。若现场自证暂时不可用（例如 lazer 尚未进入可读时钟状态），同键候选按可选段完整度比较；完整度也相同时优先候选目录中靠后的随包目录，避免 APPDATA 旧表重新获胜。

示例骨架：

```json
{
  "version": "2026.1005.0",
  "file_version": "2026.1005.0.0",
  "clr_version": "10.0.12",
  "arch": "x64",
  "vtable": "0x7ff...",
  "chain": { ... },
  "results": { ... },
  "mods": { ... },
  "score": { ... }
}
```

---

## 2. `mods` 段（模组自定义设置）

自 2026-10-20 起，lazer 表可携带可选的 `mods` 段，用于读取 `SelectedMods` 里每个 mod 对象的自定义设置（如自定义倍速、DA 的自定义 OD/HP）：

```json
"mods": {
  "bindable_value": 64,
  "difficulty_current": 96,
  "settings": {
    "DT": {"speed_change": 16, "adjust_pitch": 24},
    "NC": {"speed_change": 16},
    "HT": {"speed_change": 16, "adjust_pitch": 24},
    "DC": {"speed_change": 16},
    "DA": {"drain_rate": 16, "extended_limits": 32, "overall_difficulty": 40}
  }
}
```

### 字段说明
- `bindable_value`：普通 `Bindable<T>.Value` 的字段位移（本构建通常为 `0x40` = 64）；
- `difficulty_current`：`DifficultyBindable` 内部 `CurrentNumber` 的位移（本构建通常为 `0x60` = 96）；
- `settings`：模组缩写（acronym）→ 设置名（setting name）→ mod 对象上的字段位移。
  设置名为固定闭集（`speed_change`、`adjust_pitch`、`drain_rate`、`overall_difficulty`、`extended_limits`），表内出现未知名称会被 `validation.rs` 拒绝。

### 探针机制与维护
这一段与 `results` 一样属于**活体探针段**：`gen.exe` / Live Generator 在选歌或游玩界面、且玩家开启了速度 mod 与 mania DA 时，会现场从进程内存采样读数并写出 `mods` 段（离线 dump 链路的 `emit` 默认不产出）。
lazer 更新后如果字段顺序发生变化，探针校验失败将不会写入该段。
可通过环境变量 `MMA_LAZER_MODS_PROBE=1` 查看壳日志核对字段位移，并在必要时更新对应版本的 JSON 表与 `manifest.json`。

详细设计与活体验证分析参见 [desktop/docs/lazer-mod-settings.md](lazer-mod-settings.md)。

---

## 3. `score` 段（LaneAcc 逐判定事件）

`score` 段记录 `Player → ScoreProcessor.hitEvents`（`List<HitEvent>`）的读侧偏移，供分轨准确度（LaneAcc）在局内与回放中逐 note 获取判定事件：

```json
"score": {
  "player_score_processor": 1096,
  "hit_events": 656,
  "hit_object": 0,
  "time_offset": 16,
  "result": 24,
  "column": 72,
  "stride": 64,
  "score_info": 8,
  "score_hash": 64
}
```

### 字段说明
- `player_score_processor`：`Player` 对象上 `ScoreProcessor` 引用的字段位移；
- `hit_events`：`ScoreProcessor` 上 `hitEvents`（`List<HitEvent>`）引用的字段位移；
- `hit_object` / `time_offset` / `result`：`HitEvent` 内部字段位移（**managed** 内存布局：实测 `HitObject@0x00`、`LastHitObject@0x08`、`TimeOffset@0x10`、`Result@0x18`；注意 `Marshal.OffsetOf` 给的是 unmanaged 互操作布局，不能作为托管堆内的字段偏移）；
- `column`：`ManiaHitObject.Column` 在 HitObject 实例内的位移（通常为 `0x48` = 72）；
- `stride`：`HitEvent` 结构体在托管数组中的步长（通常为 `0x40` = 64）；
- `player_score`：`Player` 上 `Score` 字段的位移（`LegacyDatabasedScore`，实测 `0x480`）；
- `score_info` / `score_hash`：`Score.ScoreInfo` 与 `ScoreInfo.<Hash>` 的位移（实测 `0x08` / `0x40`），
  供回放暂停读取回放文件的 64-hex store key。

### 回放哈希字段（`results.score_hash` / `score.score_info` / `score.score_hash`）

这三个键只服务「回放暂停」数据面，**全部可选**：缺任何一个，读侧返回 `None`，页面显示
`Pause Data Unavailable`，不影响判定数、LaneAcc 等既有字段。

- `results.score_hash`：`ResultsScreen.Score → ScoreInfo.<Hash>`（2026.1005 实测 `0x40`）；
- `results.score_bindable_value_offset`：2026.1223 的 `SoloResultsScreenV2` 的 `score` 是 `Bindable<IScoreInfo>` —— `score_offset` 先指向该 Bindable，再按本位移（0x20）读 `value` 得到 `ScoreInfo`；旧 `ResultsScreen` 缺省此键。
- `score.score_info` / `score.score_hash`：`Player.Score → Score.ScoreInfo → ScoreInfo.<Hash>`（实测 `0x08` / `0x40`）。

**注意**：2026.1005 起 `ScoreInfo.BeatmapHash` 也是 64-hex（`.osu` 文件的 SHA-256），与
`ScoreInfo.Hash`（`.osr` 的 SHA-256）**无法只靠长度区分**。生成器在测量时用 store 目录里的
文件头判定（`.osu` 是文本 `osu file format`，`.osr` 是二进制），读侧只做 64-hex 校验，不猜。

### 探针机制与约束
这一段同样是**活体探针段**：`gen.exe` / Live Generator 在玩家游玩或观看回放时扫描 `ScoreProcessor` 字段，并通过“`LastHitObject == 上一事件 HitObject` 引用链 + 轨道列号有效范围”自证后生成；离线静态提取链路不产出此段。
若表中缺失 `score` 段，桌面壳读侧将不发射逐判定数据帧，前端 LaneAcc 卡片将优雅降级为占位展示。

---

# English Technical Reference

This document describes the schema of the `osu!lazer` memory offset tables (JSON) consumed by `desktop/src/osu/offsets/`. It is intended for developers and maintainers and is NOT distributed to end users. For user-facing guides, see [desktop/offsets/README.md](../offsets/README.md).

## 1. Schema Overview

The offset table contains metadata, validation signatures (`version`, `file_version`, `clr_version`, `vtable`), dereference pointer chains, and live-probed sections (`results`, `mods`, `score`).

### 1.0 Release revision (`revision`)

Remote updates compare a monotonic `revision` instead of string version values:

- `stable` / `ppysb` tables carry `"revision": <u64>` at the JSON top level (legacy tables default to `0`).
- `lazer` tables derive `revision` from `lazer_version`: `2026.1117` -> `20261117` (`lazer_table::lazer_revision_from_version`).
- `manifest.json` uses `schema_version = 3` and requires `manifest_signature` (signed over canonical JSON with that field removed) in addition to each table's `signature`.
- Each manifest entry carries `revision`, which must match the table content. When the remote revision equals a local same-version table but SHA-256 differs, the update still overwrites once to repair a bad table from Live Generator; identical or older revisions are skipped.
- Only `stable` / `lazer` / `ppysb` clients and single-segment basename filenames are accepted. Manifest and table JSON files must remain LF-encoded, and signatures verify exact bytes.
- `desktop/offsets/lazer/` keeps only the canonical 4-part filenames listed in `manifest.json` (for example `2026.1231.0.0__10.0.16__x64.json`); duplicate 3-part short-name copies are no longer shipped.

### 1.0.1 `runtime` section and dynamic PE metadata resolution

The `runtime` section retains only `eetype`, `module`, `screen_array` (and optional `witness` / `observed`). The `live` generator and bundled lazer JSON files **no longer emit `runtime.typedefs`** (`RuntimeSection.typedefs` stays `#[serde(default)]` for backwards compatibility):

- If a table still contains `runtime.typedefs` (legacy tables or observed entries from `emit`), it is consulted first.
- Otherwise, TypeDef names are resolved dynamically from PE metadata with session-scoped caching (Windows caches `(image_base, rid)` on `Attach` with bulk reads; Linux opens `osu.Game.dll` lazily via `DiskPe` + `FileExt::read_exact_at` and caches by `rid` without loading the 7+ MB DLL into RAM).
- **Compatibility**: Windows `v3.0.0–v3.1.1` already falls back to `read_pe_typedef_name` and remains compatible; **Linux `<= v3.1.1` lacks the `DiskPe` fallback and must upgrade before pulling a manifest whose tables omit `typedefs`**.

### 1.1 Playback clock chain (`beatmap.time.live`)

The graph cursor and the `beatmap.time.live` payload field share one chain:

```
OsuGameDesktop.beatmapClock
  → FramedBeatmapClock.interpolatedTrack
  → InterpolatingFramedClock.<CurrentTime>k__BackingField
```

When loading a table the reader resolves this chain once as a structural proof (`lazer/resolve.rs::table_probe`): `<CurrentTime>` must be a finite millisecond value and either `0` (clock not started) or a real reading `>= 0.5ms`. A lazer update can shift any hop in the chain: 2026.1117 moved `OsuGameDesktop.beatmapClock` (1240→1248), while 2026.1215 added `onlineOffsetClock` to `FramedBeatmapClock` (PR #39259) and moved `interpolatedTrack` (560→568). Reading a shifted offset lands on a different managed object as a subnormal double that rounds to 0 — the graph cursor then stays pinned at the chart start. The proof rejects such tables and prefers the same-key candidate that resolves a real clock (for example the corrected bundled table over a stale APPDATA cache). When the proof is temporarily unavailable (for example lazer is not yet in a readable clock state), same-key candidates fall back to optional-section completeness; on a tie, the later bundled candidate wins so the old APPDATA table cannot take over again.

## 2. The `mods` Section

Introduced to parse per-mod custom configurations in `SelectedMods` (e.g. custom speed multipliers, DA custom OD/HP):

- `bindable_value`: Field offset of `Bindable<T>.Value` (typically `0x40` = 64).
- `difficulty_current`: Offset of `CurrentNumber` inside `DifficultyBindable` (typically `0x60` = 96).
- `settings`: Map of acronym -> setting name -> field offset on the mod instance. Recognized setting names: `speed_change`, `adjust_pitch`, `drain_rate`, `overall_difficulty`, `extended_limits`.

This section is live-probed when speed mods and DA are active. If absent, the shell falls back to legacy speed heuristics and omits DA overall difficulty to avoid bogus values.

## 3. The `score` Section

Provides offsets for reading `Player -> ScoreProcessor.hitEvents` (`List<HitEvent>`) to support real-time per-lane accuracy (LaneAcc):

- `player_score_processor`: Field offset of `ScoreProcessor` on `Player`.
- `hit_events`: Field offset of `hitEvents` list on `ScoreProcessor`.
- `hit_object` / `time_offset` / `result`: Managed layout offsets within a `HitEvent` element (`HitObject@0x00`, `TimeOffset@0x10`, `Result@0x18`).
- `column`: Offset of `ManiaHitObject.Column` (typically `0x48` = 72).
- `stride`: Size of each `HitEvent` element in the backing array (typically `0x40` = 64).

Live-probed during gameplay/replay inspection. When missing, the hit-event reader is disabled and LaneAcc displays placeholder state safely.

### Replay hash fields (`results.score_hash` / `score.score_info` / `score.score_hash`)

These optional keys serve only the replay-pause data plane. If any required key is missing, the reader returns `None` and the page displays `Pause Data Unavailable` without affecting hits or LaneAcc.

- `results.score_hash`: `ResultsScreen.Score -> ScoreInfo.<Hash>` (`0x40` on 2026.1005).
- `results.score_bindable_value_offset`: on 2026.1223 `SoloResultsScreenV2`, `score_offset` points to `Bindable<IScoreInfo>` and this offset (`0x20`) reads `.value` to reach `ScoreInfo` (omitted on older `ResultsScreen` tables).
- `score.score_info` / `score.score_hash`: `Player.Score -> Score.ScoreInfo -> ScoreInfo.<Hash>` (`0x08` / `0x40`).
